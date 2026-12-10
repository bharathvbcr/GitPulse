<script lang="ts">
  import { untrack } from "svelte";
  import {
    Code,
    Columns,
    ExternalLink,
    Check,
    Maximize2,
    Scan,
    Sun,
    Moon,
    Grid3x3,
    Grid2x2,
    Link2,
    ImageDown,
    Info,
    Shield,
    AlertTriangle,
    FileImage,
  } from "@lucide/svelte";
  import { invoke } from "../../ipc/invoke";
  import { getFolderFileBlob, isExplorerBrowseFolder } from "../../files/explorerFolder";
  import { createAsyncGuard, type AsyncGuard } from "../../async/guard";
  import { observeResize } from "../../dom/observeResize";
  import { copyImageBlob, copyText } from "../../desktop/clipboard";
  import { currentRepoPath, repoStore } from "../../stores/repoStore";
  import type { FileBlob, LineEnding } from "../../files/types";
  import { formatBytes, type PreviewViewMode } from "../../files/previewState";
  import {
    computeSvgDisplaySize,
    extractSvgBlobText,
    inlineLocalSvgAssets,
    isSvgFile,
    loadSvgPreviewPreferences,
    MAX_SVG_PREVIEW_BYTES,
    prepareSvgPreviewDocument,
    resolveSvgPreviewShortcut,
    saveSvgPreviewPreferences,
    stepSvgZoom,
    SVG_ZOOM_MAX,
    SVG_ZOOM_MIN,
    svgPreviewModeStore,
    validateSvgXmlInDom,
    type InlinedSvgAssetResult,
    type PreparedSvgDocument,
    type SvgCanvasSurface,
    type SvgSplitDirection,
  } from "../../files/svgPreview";
  import MarkupPreviewShell, { type MarkupShellLabels } from "./MarkupPreviewShell.svelte";
  import LanguageLogo from "../LanguageLogo.svelte";
  import ScrollCue from "../ScrollCue.svelte";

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

  const SVG_LABELS: MarkupShellLabels = {
    formatName: "SVG",
    previewTitle: "Rendered SVG preview",
    splitVerticalTitle: "Split view: SVG code above rendered preview",
    splitHorizontalTitle: "Split view: SVG code and rendered preview side by side",
    codeTitle: "SVG source editor with line numbers and find",
    refreshAriaLabel: "Refresh SVG preview and local assets",
    refreshTitle: "Refresh preview and re-read local image assets from disk",
    copyAriaLabel: "Copy SVG source",
    copyTitle: "Copy raw SVG XML source",
    openExternalLabel: "Open in app",
    openExternalAriaLabel: "Open in external app",
    openExternalTitle: "Open SVG file in default application",
    openExternalTestId: "svg-open-external",
  };

  const repoPath = $derived(repoPathOverride ?? $currentRepoPath);
  const extractedRaw = $derived(extractSvgBlobText(blob));
  const extracted = $derived(readOnly ? { ...extractedRaw, fromBase64: true } : extractedRaw);
  const sourceContent = $derived(extracted.text);
  const rawContent = $derived(draftContent ?? sourceContent);

  const EMPTY_ASSETS: InlinedSvgAssetResult = {
    images: {},
    inlinedImageCount: 0,
    missingAssets: [],
    skippedCapCount: 0,
  };

  const initialPrefs = untrack(() => loadSvgPreviewPreferences());
  let fitMode = $state(true);
  let zoom = $state(100);
  let canvasSurface = $state<SvgCanvasSurface>(initialPrefs.canvasSurface);
  let showBounds = $state(initialPrefs.showBounds);
  let showInspector = $state(false);
  let copiedExtra = $state<"data-uri" | "png" | null>(null);
  let isPanning = $state(false);
  let refreshNonce = $state(0);
  let isRefreshing = $state(false);
  let imgLoadError = $state<string | null>(null);

  let subBar: HTMLDivElement | undefined = $state();
  let stageEl: HTMLDivElement | undefined = $state();
  let previewImgEl: HTMLImageElement | undefined = $state();
  let stageWidth = $state(0);
  let stageHeight = $state(0);
  let copiedTimer: ReturnType<typeof setTimeout> | null = null;
  let stopPanDrag: (() => void) | null = null;
  let stageMeasureRafId = 0;

  /** Total chrome (p-3 = 24px + 1px border × 2 = 26px + 2px subpixel guard) around the artboard inside the stage content box. */
  const STAGE_SURFACE_CHROME_PX = 28;
  const PNG_EXPORT_MAX_DIM = 4096;

  let previewedContent = $state(untrack(() => rawContent));
  let inlinedAssets = $state<InlinedSvgAssetResult>(EMPTY_ASSETS);
  let lastAssetKey = "";
  let assetGuard: AsyncGuard | null = null;

  function setCanvasSurface(next: SvgCanvasSurface) {
    canvasSurface = next;
    saveSvgPreviewPreferences({ canvasSurface: next });
  }

  function toggleBounds() {
    showBounds = !showBounds;
    saveSvgPreviewPreferences({ showBounds });
  }

  function handleSplitDirectionChange(next: SvgSplitDirection) {
    saveSvgPreviewPreferences({ preferredSplitDirection: next });
  }

  function handleFileChange() {
    fitMode = true;
    zoom = 100;
    imgLoadError = null;
    inlinedAssets = EMPTY_ASSETS;
    lastAssetKey = "";
  }

  function handleRefresh() {
    lastAssetKey = "";
    imgLoadError = null;
  }

  // Key the preview `<img>` by file identity + `refreshNonce` so clicking Refresh
  // always forces a clean image reload even when the SVG markup is unchanged.
  const imgKey = $derived(`${repoPath ?? ""}\0${filePath}\0${refreshNonce}`);

  const prepared = $derived<PreparedSvgDocument>(
    prepareSvgPreviewDocument(previewedContent, {
      canvas: canvasSurface,
      inlinedImages: inlinedAssets.images,
    }),
  );

  const domXmlError = $derived(
    !prepared.tooLarge && !prepared.empty && !prepared.parseError && prepared.normalizedXml
      ? validateSvgXmlInDom(prepared.normalizedXml)
      : null,
  );

  $effect(() => {
    void prepared.dataUrl;
    void refreshNonce;
    untrack(() => {
      imgLoadError = null;
    });
  });

  const effectiveParseError = $derived(
    extracted.hasNul
      ? "SVG contains NUL bytes and cannot be rendered as XML."
      : extracted.invalidBase64
        ? "SVG base64 payload couldn't be decoded."
        : (prepared.parseError ?? domXmlError ?? imgLoadError),
  );

  const hasLocalSvgRef = $derived(
    prepared.stats.localImageRefs.some((ref) => isSvgFile(ref)),
  );

  // Include `blob.disk_base` so saves and disk reloads re-read local `<image>` assets
  // automatically without re-fetching per keystroke; include `canvasSurface` only when
  // a child `.svg` image needs matching `currentColor` ink.
  const assetSignature = $derived(
    `${repoPath ?? ""}\0${filePath}\0${folderMode ? "1" : "0"}\0${blob.disk_base ?? ""}\0${refreshNonce}\0${hasLocalSvgRef ? canvasSurface : ""}\0${prepared.stats.localImageRefs.join("|")}`,
  );

  $effect(() => {
    const sig = assetSignature;
    const repo = repoPath;
    const file = filePath;
    const svg = previewedContent;
    const canvas = canvasSurface;
    const useFolderBlob = folderMode;
    const hasLocalRefs = prepared.stats.localImageRefs.length > 0;
    if (!hasLocalRefs || !repo || !file || prepared.tooLarge || prepared.empty) {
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
    void inlineLocalSvgAssets(
      svg,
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
      { canvas },
    ).then((result) => {
      if (!guard.isLive()) return;
      inlinedAssets = result;
      isRefreshing = false;
    });
    return () => guard.cancel();
  });

  function readElementContentBox(el: HTMLElement): { readonly width: number; readonly height: number } {
    const style = getComputedStyle(el);
    const padX = (Number.parseFloat(style.paddingLeft) || 0) + (Number.parseFloat(style.paddingRight) || 0);
    const padY = (Number.parseFloat(style.paddingTop) || 0) + (Number.parseFloat(style.paddingBottom) || 0);
    return {
      width: Math.max(0, el.clientWidth - padX),
      height: Math.max(0, el.clientHeight - padY),
    };
  }

  function syncStageDimensions(w: number, h: number) {
    const nextW = Number.isFinite(w) && w > 0 ? Math.floor(w) : 0;
    const nextH = Number.isFinite(h) && h > 0 ? Math.floor(h) : 0;
    if (nextW !== stageWidth) stageWidth = nextW;
    if (nextH !== stageHeight) stageHeight = nextH;
  }

  function scheduleStageMeasure() {
    const el = stageEl;
    if (!el) return;
    const measure = () => {
      const box = readElementContentBox(el);
      syncStageDimensions(box.width, box.height);
    };
    measure();
    if (typeof requestAnimationFrame !== "function") return;
    if (stageMeasureRafId) cancelAnimationFrame(stageMeasureRafId);
    stageMeasureRafId = requestAnimationFrame(() => {
      stageMeasureRafId = 0;
      measure();
    });
  }

  $effect(() => {
    const el = stageEl;
    if (!el) return;
    const initialBox = readElementContentBox(el);
    untrack(() => syncStageDimensions(initialBox.width, initialBox.height));
    return observeResize(el, (entries) => {
      const rect = entries.find((entry) => entry.target === el)?.contentRect ?? entries[0]?.contentRect;
      if (rect) syncStageDimensions(rect.width, rect.height);
    });
  });

  // Re-measure the stage when sibling chrome or SVG status changes height:
  // WebKitGTK 2.50.4 can omit ResizeObserver delivery on a nested flex child
  // inside a CSS container when only a sibling's intrinsic height changes.
  $effect(() => {
    void stageEl;
    void prepared;
    void inlinedAssets;
    void effectiveParseError;
    untrack(scheduleStageMeasure);
  });

  const displaySize = $derived(
    computeSvgDisplaySize({
      intrinsicWidth: prepared.stats.intrinsicWidth,
      intrinsicHeight: prepared.stats.intrinsicHeight,
      stageWidth,
      stageHeight,
      fit: fitMode,
      zoom,
      inset: STAGE_SURFACE_CHROME_PX,
    }),
  );

  const canRenderStageImage = $derived(
    !prepared.tooLarge && !prepared.empty && !effectiveParseError && Boolean(prepared.dataUrl),
  );

  const canPan = $derived(
    !fitMode &&
      canRenderStageImage &&
      stageWidth > 0 &&
      stageHeight > 0 &&
      (displaySize.width + 26 > stageWidth || displaySize.height + 26 > stageHeight),
  );

  const shownPercent = $derived(fitMode ? displaySize.effectivePercent : zoom);
  const totalInlinedImages = $derived(
    Math.max(prepared.inlinedImageCount, inlinedAssets.inlinedImageCount),
  );
  const sanitizedCount = $derived(
    prepared.stats.scriptCount +
      prepared.stats.eventHandlerCount +
      prepared.stats.unsafeHrefCount +
      prepared.stats.unsafeSmilCount +
      prepared.stats.strippedStylesheetPiCount +
      (prepared.stats.strippedDtd ? 1 : 0),
  );
  const inspectorNoticeCount = $derived(
    sanitizedCount +
      prepared.stats.externalRefCount +
      inlinedAssets.missingAssets.length +
      inlinedAssets.skippedCapCount +
      (effectiveParseError ? 1 : 0),
  );

  /** The zoom the stage shows now: the fitted percent while fitting, else the set zoom. */
  function currentZoomPercent(): number {
    return fitMode
      ? Math.max(SVG_ZOOM_MIN, Math.min(SVG_ZOOM_MAX, displaySize.effectivePercent))
      : zoom;
  }

  function handleStepZoom(delta: 1 | -1) {
    const current = currentZoomPercent();
    fitMode = false;
    zoom = stepSvgZoom(current, delta);
  }

  // Ctrl/⌘ + wheel (and trackpad pinch) zoom.
  function handleStageWheel(event: WheelEvent) {
    if (!event.ctrlKey && !event.metaKey) return;
    if (!canRenderStageImage) return;
    event.preventDefault();
    if (event.deltaY === 0) return;
    const current = currentZoomPercent();
    fitMode = false;
    if (Math.abs(event.deltaY) >= 40) {
      zoom = stepSvgZoom(current, event.deltaY < 0 ? 1 : -1);
    } else {
      const factor = Math.exp(-event.deltaY * 0.01);
      let next = Math.round(current * factor);
      if (next === current) next = current + (event.deltaY < 0 ? 1 : -1);
      zoom = Math.max(SVG_ZOOM_MIN, Math.min(SVG_ZOOM_MAX, next));
    }
  }

  function resetZoomActual() {
    fitMode = false;
    zoom = 100;
  }

  // Direct stage manipulation: Ctrl/⌘ + wheel (and trackpad pinch) zoom + click-drag pan.
  $effect(() => {
    const el = stageEl;
    if (!el) return;

    const onPointerDown = (event: PointerEvent) => {
      if (event.button !== 0) return;
      const target = event.target as HTMLElement | null;
      if (target?.closest("button, a, input, textarea, select")) return;
      // Preserve native classic scrollbar dragging when scrollbars occupy layout space.
      const rect = el.getBoundingClientRect();
      const onVerticalScrollbar =
        el.offsetWidth > el.clientWidth + el.clientLeft &&
        event.clientX >= rect.left + el.clientLeft + el.clientWidth;
      const onHorizontalScrollbar =
        el.offsetHeight > el.clientHeight + el.clientTop &&
        event.clientY >= rect.top + el.clientTop + el.clientHeight;
      if (onVerticalScrollbar || onHorizontalScrollbar) return;
      el.focus({ preventScroll: true });
      const overflows =
        canPan || el.scrollWidth > el.clientWidth + 1 || el.scrollHeight > el.clientHeight + 1;
      if (!overflows || !canRenderStageImage) return;
      event.preventDefault();
      stopPanDrag?.();
      const startX = event.clientX;
      const startY = event.clientY;
      const startScrollLeft = el.scrollLeft;
      const startScrollTop = el.scrollTop;
      isPanning = true;
      const onMove = (moveEvent: PointerEvent) => {
        el.scrollLeft = startScrollLeft - (moveEvent.clientX - startX);
        el.scrollTop = startScrollTop - (moveEvent.clientY - startY);
      };
      const cleanup = () => {
        isPanning = false;
        window.removeEventListener("pointermove", onMove);
        window.removeEventListener("pointerup", cleanup);
        window.removeEventListener("pointercancel", cleanup);
        if (stopPanDrag === cleanup) stopPanDrag = null;
      };
      stopPanDrag = cleanup;
      window.addEventListener("pointermove", onMove);
      window.addEventListener("pointerup", cleanup);
      window.addEventListener("pointercancel", cleanup);
    };

    el.addEventListener("wheel", handleStageWheel, { passive: false });
    el.addEventListener("pointerdown", onPointerDown);
    return () => {
      el.removeEventListener("wheel", handleStageWheel);
      el.removeEventListener("pointerdown", onPointerDown);
      stopPanDrag?.();
    };
  });

  // Scoped preview keyboard shortcuts: +/= zoom in, - zoom out, 0 Fit, 1 1:1, b Bounds.
  function handleRootKeydown(event: KeyboardEvent, viewMode: PreviewViewMode) {
    if (event.defaultPrevented || viewMode === "code") return;
    const target = event.target as HTMLElement | null;
    if (
      target &&
      (target.isContentEditable ||
        target.tagName === "INPUT" ||
        target.tagName === "TEXTAREA" ||
        target.tagName === "SELECT" ||
        Boolean(target.closest('[contenteditable="true"], [contenteditable=""], .cm-editor, [data-svg-split-code]')))
    ) {
      return;
    }
    const action = resolveSvgPreviewShortcut(event);
    if (!action) return;
    event.preventDefault();
    if (action === "zoom-in") handleStepZoom(1);
    else if (action === "zoom-out") handleStepZoom(-1);
    else if (action === "fit") fitMode = true;
    else if (action === "actual") resetZoomActual();
    else if (action === "bounds") toggleBounds();
  }

  function clearCopiedExtra() {
    if (copiedTimer) {
      clearTimeout(copiedTimer);
      copiedTimer = null;
    }
    copiedExtra = null;
  }

  function flashCopiedExtra(kind: "data-uri" | "png") {
    copiedExtra = kind;
    if (copiedTimer) clearTimeout(copiedTimer);
    copiedTimer = setTimeout(() => {
      copiedTimer = null;
      copiedExtra = null;
    }, 1800);
  }

  async function handleCopyDataUri(clearCopiedSource: () => void) {
    if (!canRenderStageImage) return;
    if (!(await copyText(prepared.dataUrl))) {
      repoStore.setError("Couldn't copy data URI to clipboard");
      return;
    }
    clearCopiedSource();
    flashCopiedExtra("data-uri");
  }

  function rasterizeCurrentSvgToPngBlob(
    dataUrl: string,
    intrinsicWidth: number,
    intrinsicHeight: number,
    existingImg: HTMLImageElement | undefined,
  ): Promise<Blob> {
    return new Promise<Blob>((resolve, reject) => {
      const renderImage = (img: HTMLImageElement) => {
        try {
          const baseW = Math.max(1, intrinsicWidth || img.naturalWidth || 300);
          const baseH = Math.max(1, intrinsicHeight || img.naturalHeight || 150);
          const dpr = typeof window !== "undefined" ? Math.min(2, Math.max(1, window.devicePixelRatio || 1)) : 1;
          const clampedScale = Math.min(dpr, PNG_EXPORT_MAX_DIM / Math.max(baseW, baseH));
          const outW = Math.max(1, Math.round(baseW * clampedScale));
          const outH = Math.max(1, Math.round(baseH * clampedScale));
          const canvas = document.createElement("canvas");
          canvas.width = outW;
          canvas.height = outH;
          const ctx = canvas.getContext("2d");
          if (!ctx) {
            reject(new Error("Canvas 2D context unavailable"));
            return;
          }
          ctx.drawImage(img, 0, 0, outW, outH);
          canvas.toBlob((blob) => {
            if (blob) resolve(blob);
            else reject(new Error("PNG rasterization produced an empty image"));
          }, "image/png");
        } catch (err) {
          reject(err instanceof Error ? err : new Error(String(err)));
        }
      };

      if (existingImg && existingImg.complete && existingImg.naturalWidth > 0 && existingImg.src === dataUrl) {
        renderImage(existingImg);
        return;
      }

      const offscreen = new Image();
      offscreen.onload = () => renderImage(offscreen);
      offscreen.onerror = () => reject(new Error("Couldn't decode SVG for PNG export"));
      offscreen.src = dataUrl;
    });
  }

  async function handleCopyPng(clearCopiedSource: () => void) {
    if (!canRenderStageImage) return;
    const pngPromise = rasterizeCurrentSvgToPngBlob(
      prepared.dataUrl,
      prepared.stats.intrinsicWidth,
      prepared.stats.intrinsicHeight,
      previewImgEl,
    );
    if (!(await copyImageBlob(pngPromise, "image/png"))) {
      repoStore.setError("Couldn't copy PNG image to clipboard");
      return;
    }
    clearCopiedSource();
    flashCopiedExtra("png");
  }

  function formatDimension(value: number): string {
    return Number.isInteger(value) ? String(value) : String(Math.round(value * 10) / 10);
  }

  $effect(() => {
    return () => {
      assetGuard?.cancel();
      stopPanDrag?.();
      if (copiedTimer) clearTimeout(copiedTimer);
      if (stageMeasureRafId) cancelAnimationFrame(stageMeasureRafId);
    };
  });
</script>

<MarkupPreviewShell
  prefix="svg"
  modeStore={svgPreviewModeStore}
  labels={SVG_LABELS}
  {filePath}
  {blob}
  {repoPathOverride}
  {readOnly}
  codeReadOnly={extracted.fromBase64}
  {sourceContent}
  {draftContent}
  {dirty}
  {onSave}
  {onDraftChange}
  {onRequestDiscard}
  {revealTarget}
  {onSendSelectionToAgent}
  {isRefreshing}
  initialSplitDirection={initialPrefs.preferredSplitDirection}
  onSplitDirectionChange={handleSplitDirectionChange}
  onFileChange={handleFileChange}
  onRefresh={handleRefresh}
  onRootKeydown={handleRootKeydown}
  onCopiedSource={clearCopiedExtra}
  onChromeLayoutChange={scheduleStageMeasure}
  bind:previewedContent
  bind:refreshNonce
  bind:showInspector
>
  {#snippet leftToolbar(ctx)}
    <div class="hidden @3xs/svgview:flex items-center gap-1.5 py-0.5 px-2 rounded-full bg-surface border border-edge shadow-xs">
      <LanguageLogo {filePath} size={13} class="shrink-0" />
      <span class="hidden @2xl/svgview:inline font-semibold text-textPrimary text-meta">SVG Preview</span>
      <span class="hidden @3xl/svgview:inline-flex gp-chip font-mono" data-tone="accent" data-kind="count">.SVG</span>
      {#if ctx.viewMode !== "code"}
        <span
          class="w-1.5 h-1.5 rounded-full shrink-0 {ctx.liveAutoUpdate ? 'bg-ok' : 'bg-warn'}"
          title={ctx.liveAutoUpdate ? "Live auto-update active" : "Live auto-update paused"}
          aria-hidden="true"
        ></span>
      {/if}
    </div>

    {#if prepared.stats.title}
      <span
        class="hidden @4xl/svgview:inline text-meta text-textMuted max-w-44 truncate"
        title={`SVG title: ${prepared.stats.title}`}
      >{prepared.stats.title}</span>
    {/if}

    <button
      type="button"
      onclick={ctx.toggleInspector}
      aria-pressed={ctx.showInspector}
      aria-label="{ctx.showInspector ? 'Hide' : 'Show'} SVG document details"
      title="Inspect SVG dimensions, elements, inlined images, and safety status"
      data-testid="svg-inspector-toggle"
      class="gp-btn text-meta {ctx.showInspector
        ? 'border-accent/65 bg-accent/15 text-accent font-semibold'
        : inspectorNoticeCount > 0
          ? 'text-warn'
          : ''}"
      data-size="sm"
    >
      <Info size={12} />
      <span class="hidden @xl/svgview:inline">Details</span>
      {#if inspectorNoticeCount > 0}
        <span class="text-micro font-mono tabular-nums">({inspectorNoticeCount})</span>
      {/if}
    </button>
  {/snippet}

  {#snippet extraRightActions(ctx)}
    <button
      type="button"
      onclick={() => handleCopyDataUri(ctx.clearCopiedSource)}
      disabled={!canRenderStageImage}
      aria-label="Copy SVG data URI"
      title="Copy sanitized base64 SVG data URI"
      data-testid="svg-copy-data-uri"
      class="gp-btn text-meta"
      data-size="sm"
    >
      {#if copiedExtra === "data-uri"}
        <Check size={11} class="text-ok" />
        <span class="hidden @2xl/svgview:inline text-ok font-semibold">Copied URI</span>
      {:else}
        <Link2 size={11} />
        <span class="hidden @2xl/svgview:inline">Data URI</span>
      {/if}
    </button>

    <button
      type="button"
      onclick={() => handleCopyPng(ctx.clearCopiedSource)}
      disabled={!canRenderStageImage}
      aria-label="Copy SVG as PNG"
      title="Rasterize SVG and copy PNG image to clipboard"
      data-testid="svg-copy-png"
      class="gp-btn text-meta"
      data-size="sm"
    >
      {#if copiedExtra === "png"}
        <Check size={11} class="text-ok" />
        <span class="hidden @2xl/svgview:inline text-ok font-semibold">Copied PNG</span>
      {:else}
        <ImageDown size={11} />
        <span class="hidden @2xl/svgview:inline">PNG</span>
      {/if}
    </button>
  {/snippet}

  {#snippet inspectorBody()}
    <div class="flex flex-wrap items-center gap-2">
      <span class="gp-chip font-mono" data-tone="neutral">{formatBytes(prepared.stats.byteCount)}</span>
      <span class="gp-chip font-mono" data-tone="neutral">{prepared.stats.lineCount} lines</span>
      <span class="gp-chip font-mono" data-tone="accent">
        {formatDimension(prepared.stats.intrinsicWidth)} × {formatDimension(prepared.stats.intrinsicHeight)} px{prepared.stats.dimensionSource !== "attributes" ? ` (${prepared.stats.dimensionSource})` : ""}
      </span>
      {#if prepared.stats.viewBox}
        <span class="gp-chip font-mono" data-tone="neutral">viewBox {prepared.stats.viewBox.raw}</span>
      {/if}
      <span class="gp-chip font-mono" data-tone="neutral">{prepared.stats.elementCount} {prepared.stats.elementCount === 1 ? "element" : "elements"}</span>
      {#if prepared.stats.pathCount > 0}
        <span class="gp-chip font-mono" data-tone="neutral">{prepared.stats.pathCount} {prepared.stats.pathCount === 1 ? "path" : "paths"}</span>
      {/if}
      {#if prepared.stats.shapeCount > 0}
        <span class="gp-chip font-mono" data-tone="neutral">{prepared.stats.shapeCount} {prepared.stats.shapeCount === 1 ? "shape" : "shapes"}</span>
      {/if}
      {#if prepared.stats.textCount > 0}
        <span class="gp-chip font-mono" data-tone="neutral">{prepared.stats.textCount} text</span>
      {/if}
      {#if prepared.stats.groupCount > 0}
        <span class="gp-chip font-mono" data-tone="neutral">{prepared.stats.groupCount} {prepared.stats.groupCount === 1 ? "group" : "groups"}</span>
      {/if}
      {#if prepared.stats.imageCount > 0}
        <span class="gp-chip font-mono" data-tone="neutral">{prepared.stats.imageCount} {prepared.stats.imageCount === 1 ? "image" : "images"}</span>
      {/if}
      {#if prepared.stats.animationCount > 0}
        <span class="gp-chip font-mono" data-tone="neutral">{prepared.stats.animationCount} {prepared.stats.animationCount === 1 ? "animation" : "animations"}</span>
      {/if}
      {#if prepared.stats.defsCount > 0}
        <span class="gp-chip font-mono" data-tone="neutral">{prepared.stats.defsCount} defs</span>
      {/if}
      {#if prepared.stats.foreignObjectCount > 0}
        <span class="gp-chip font-mono" data-tone="warn">{prepared.stats.foreignObjectCount} foreignObject</span>
      {/if}
      {#if prepared.stats.usesCurrentColor}
        <span class="gp-chip font-mono" data-tone="accent">currentColor</span>
      {/if}
      {#if totalInlinedImages > 0}
        <span class="gp-chip font-mono" data-tone="accent">{totalInlinedImages} local {totalInlinedImages === 1 ? "image" : "images"} inlined</span>
      {/if}
    </div>

    {#if prepared.stats.description}
      <p class="text-micro text-textMuted" data-testid="svg-inspector-desc">
        <span class="font-medium text-textPrimary">Description:</span> {prepared.stats.description}
      </p>
    {/if}

    {#if prepared.synthesizedViewBox}
      <p class="text-micro text-textMuted" data-testid="svg-inspector-viewbox-note">
        No <code class="font-mono">viewBox</code> declared — preview synthesized <code class="font-mono">0 0 {formatDimension(prepared.stats.intrinsicWidth)} {formatDimension(prepared.stats.intrinsicHeight)}</code> for scaling.
      </p>
    {/if}

    {#if prepared.addedXmlns}
      <p class="text-micro text-textMuted" data-testid="svg-inspector-xmlns-note">
        Missing SVG <code class="font-mono">xmlns</code> declaration — auto-added in preview for standalone rendering.
      </p>
    {/if}

    {#if sanitizedCount > 0}
      <p class="text-micro text-warn flex items-center gap-1.5">
        <Shield size={11} class="shrink-0" />
        <span>
          Stripped in preview for safety:
          {prepared.stats.scriptCount} {prepared.stats.scriptCount === 1 ? "script" : "scripts"},
          {prepared.stats.eventHandlerCount} event {prepared.stats.eventHandlerCount === 1 ? "handler" : "handlers"},
          {prepared.stats.unsafeHrefCount} unsafe {prepared.stats.unsafeHrefCount === 1 ? "link" : "links"}{prepared.stats.unsafeSmilCount > 0 ? `, ${prepared.stats.unsafeSmilCount} unsafe ${prepared.stats.unsafeSmilCount === 1 ? "animation target" : "animation targets"}` : ""}{prepared.stats.strippedStylesheetPiCount > 0 ? `, ${prepared.stats.strippedStylesheetPiCount} xml-stylesheet ${prepared.stats.strippedStylesheetPiCount === 1 ? "instruction" : "instructions"}` : ""}{prepared.stats.strippedDtd ? ", DTD declarations" : ""}.
        </span>
      </p>
    {/if}

    {#if prepared.stats.externalRefCount > 0}
      <p class="text-micro text-textMuted">
        {prepared.stats.externalRefCount} external resource {prepared.stats.externalRefCount === 1 ? "reference is" : "references are"} blocked in isolated SVG preview.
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

    {#if effectiveParseError}
      <p class="text-micro text-danger font-mono">{effectiveParseError}</p>
    {/if}
  {/snippet}

  {#snippet previewControls(ctx)}
    <!-- Preview Controls Bar (fit, 1:1, zoom, bounds, canvas surface) -->
    <div class="relative shrink-0 select-none" data-tip-place="above" data-svg-controls-bar>
      <div bind:this={subBar} class="gp-header-scroll">
        <div class="flex items-center justify-between gap-2 px-2.5 py-1 min-w-max w-full">
          <div class="flex items-center gap-1.5 shrink-0">
            <button
              type="button"
              onclick={() => (fitMode = true)}
              aria-pressed={fitMode}
              aria-label="Fit SVG to preview pane"
              title="Scale SVG to fit the preview pane (0)"
              data-testid="svg-zoom-fit"
              class="gp-btn px-1.5! py-0.5! text-micro flex items-center gap-1 {fitMode
                ? 'border-accent/65 bg-accent/15 text-accent font-medium'
                : ''}"
              data-size="sm"
            >
              <Maximize2 size={11} />
              <span>Fit</span>
            </button>

            <button
              type="button"
              onclick={resetZoomActual}
              aria-pressed={!fitMode && zoom === 100}
              aria-label="Actual 1:1 size"
              title="Display SVG at intrinsic 1:1 size (1)"
              data-testid="svg-zoom-actual"
              class="gp-btn px-1.5! py-0.5! text-micro flex items-center gap-1 {!fitMode && zoom === 100
                ? 'border-accent/65 bg-accent/15 text-accent font-medium'
                : ''}"
              data-size="sm"
            >
              <span>1:1</span>
            </button>

            <div class="flex items-center rounded-full border border-edge bg-surface px-1 gap-0.5" role="group" aria-label="SVG zoom">
              <button
                type="button"
                onclick={() => handleStepZoom(-1)}
                disabled={!fitMode && zoom <= SVG_ZOOM_MIN}
                aria-label="Zoom out SVG"
                title="Zoom out (-)"
                data-testid="svg-zoom-out"
                class="gp-icon-btn text-xs"
                data-size="sm"
              >−</button>
              <button
                type="button"
                onclick={resetZoomActual}
                aria-label="Reset SVG zoom to 100%"
                title="Reset zoom to 100% (1)"
                data-testid="svg-zoom-reset"
                class="text-micro font-mono text-textMuted hover:text-textPrimary min-w-10 text-center tabular-nums"
              >{shownPercent}%</button>
              <button
                type="button"
                onclick={() => handleStepZoom(1)}
                disabled={!fitMode && zoom >= SVG_ZOOM_MAX}
                aria-label="Zoom in SVG"
                title="Zoom in (+)"
                data-testid="svg-zoom-in"
                class="gp-icon-btn text-xs"
                data-size="sm"
              >+</button>
            </div>

            <span class="text-micro font-mono text-textMuted tabular-nums shrink-0" data-testid="svg-dimensions">
              {formatDimension(prepared.stats.intrinsicWidth)} × {formatDimension(prepared.stats.intrinsicHeight)} px
            </span>
          </div>

          <div class="flex items-center gap-1.5 shrink-0">
            <button
              type="button"
              onclick={toggleBounds}
              aria-pressed={showBounds}
              aria-label="{showBounds ? 'Hide' : 'Show'} SVG bounding box"
              title={showBounds ? "Hide SVG artboard bounds (B)" : "Show SVG artboard bounds (B)"}
              data-testid="svg-bounds-toggle"
              class="gp-btn px-1.5! py-0.5! text-micro flex items-center gap-1 {showBounds
                ? 'border-accent/65 bg-accent/15 text-accent font-medium'
                : ''}"
              data-size="sm"
            >
              <Scan size={11} />
              <span>Bounds</span>
            </button>

            <div class="flex items-center rounded-full border border-edge bg-surface p-0.5 gap-0.5" role="group" aria-label="SVG canvas surface">
              <button
                type="button"
                onclick={() => setCanvasSurface("light")}
                aria-pressed={canvasSurface === "light"}
                aria-label="Light SVG canvas"
                title="Light paper canvas"
                data-testid="svg-canvas-light"
                class="gp-icon-btn {canvasSurface === 'light' ? 'text-accent bg-accent/15' : ''}"
                data-size="sm"
              >
                <Sun size={11} />
              </button>
              <button
                type="button"
                onclick={() => setCanvasSurface("dark")}
                aria-pressed={canvasSurface === "dark"}
                aria-label="Dark SVG canvas"
                title="Dark canvas"
                data-testid="svg-canvas-dark"
                class="gp-icon-btn {canvasSurface === 'dark' ? 'text-accent bg-accent/15' : ''}"
                data-size="sm"
              >
                <Moon size={11} />
              </button>
              <button
                type="button"
                onclick={() => setCanvasSurface("grid")}
                aria-pressed={canvasSurface === "grid"}
                aria-label="Light transparency grid canvas"
                title="Light transparency grid canvas"
                data-testid="svg-canvas-grid"
                class="gp-icon-btn {canvasSurface === 'grid' ? 'text-accent bg-accent/15' : ''}"
                data-size="sm"
              >
                <Grid3x3 size={11} />
              </button>
              <button
                type="button"
                onclick={() => setCanvasSurface("dark-grid")}
                aria-pressed={canvasSurface === "dark-grid"}
                aria-label="Dark transparency grid canvas"
                title="Dark transparency grid canvas"
                data-testid="svg-canvas-dark-grid"
                class="gp-icon-btn {canvasSurface === 'dark-grid' ? 'text-accent bg-accent/15' : ''}"
                data-size="sm"
              >
                <Grid2x2 size={11} />
              </button>
            </div>

            {#if sanitizedCount > 0}
              <button
                type="button"
                onclick={ctx.toggleInspector}
                class="gp-chip font-mono cursor-pointer"
                data-tone="warn"
                data-testid="svg-sanitized-badge"
                title="Active content was stripped in preview for safety. Click for details."
              >
                <Shield size={10} />
                <span>{sanitizedCount} {sanitizedCount === 1 ? "item" : "items"} stripped</span>
              </button>
            {/if}
          </div>
        </div>
      </div>
      <ScrollCue target={subBar} axis="x" />
    </div>
  {/snippet}

  {#snippet previewStage(ctx)}
    <!-- Preview Stage (`m-auto` inside `overflow-auto` keeps top-left reachable when zoomed) -->
    <div
      bind:this={stageEl}
      tabindex="-1"
      class="flex-1 min-h-0 min-w-0 overflow-auto gp-scroll flex p-6 bg-background/80 focus:outline-none {isPanning
        ? 'cursor-grabbing select-none'
        : canPan
          ? 'cursor-grab'
          : ''}"
      data-svg-stage
      data-svg-pannable={canPan ? "true" : "false"}
      data-svg-panning={isPanning ? "true" : "false"}
    >
      {#if prepared.tooLarge}
        <div
          class="m-auto flex flex-col items-center justify-center p-6 text-center gap-3 max-w-md"
          data-testid="svg-too-large"
        >
          <AlertTriangle size={24} class="text-warn" />
          <div class="space-y-1">
            <p class="text-sm font-semibold text-textPrimary">This SVG file is too large for inline live preview</p>
            <p class="text-meta text-textMuted">
              File size is {formatBytes(prepared.stats.byteCount)} (limit {formatBytes(MAX_SVG_PREVIEW_BYTES)}).
              Inspect it in Code view or open it in an external application.
            </p>
          </div>
          <div class="flex items-center gap-2">
            <button type="button" class="gp-btn text-meta" data-size="sm" onclick={() => ctx.setMode("code")}>
              <Code size={12} />
              <span>Open Code</span>
            </button>
            {#if !readOnly}
              <button type="button" class="gp-btn text-meta" data-variant="primary" data-size="sm" onclick={ctx.openExternally}>
                <ExternalLink size={12} />
                <span>Open in app</span>
              </button>
            {/if}
          </div>
        </div>
      {:else if effectiveParseError}
        <div
          class="m-auto flex flex-col items-center justify-center p-6 text-center gap-3 max-w-md"
          role="alert"
          data-testid="svg-parse-error"
        >
          <AlertTriangle size={24} class="text-danger" />
          <div class="space-y-1">
            <p class="text-sm font-semibold text-textPrimary">Couldn't render SVG markup</p>
            <p class="text-meta font-mono text-textMuted wrap-break-word">{effectiveParseError}</p>
          </div>
          {#if ctx.viewMode === "preview"}
            <div class="flex items-center gap-2">
              <button type="button" class="gp-btn text-meta" data-size="sm" onclick={() => ctx.setMode("split")}>
                <Columns size={12} />
                <span>Edit in Split</span>
              </button>
              <button type="button" class="gp-btn text-meta" data-size="sm" onclick={() => ctx.setMode("code")}>
                <Code size={12} />
                <span>Open Code</span>
              </button>
            </div>
          {/if}
        </div>
      {:else if prepared.empty}
        <div
          class="m-auto flex flex-col items-center justify-center p-6 text-center gap-3 max-w-md"
          data-testid="svg-empty-state"
        >
          <FileImage size={24} class="text-textMuted" />
          <div class="space-y-1">
            <p class="text-sm font-semibold text-textPrimary">Empty SVG document</p>
            <p class="text-meta text-textMuted">
              Add an <code class="font-mono">&lt;svg&gt;</code> element in Code or Split view to render a live preview.
            </p>
          </div>
          {#if ctx.viewMode === "preview"}
            <button type="button" class="gp-btn text-meta" data-variant="primary" data-size="sm" onclick={() => ctx.setMode("split")}>
              <Columns size={12} />
              <span>Open Split</span>
            </button>
          {/if}
        </div>
      {:else}
        <div
          class="m-auto shrink-0 rounded-xl border border-edgeStrong shadow-card p-3 flex items-center justify-center svg-canvas-surface {canvasSurface === 'grid'
            ? 'svg-grid-surface'
            : canvasSurface === 'dark-grid'
              ? 'svg-grid-dark-surface'
              : ''}"
          data-svg-canvas={canvasSurface}
          data-svg-bounds={showBounds ? "true" : "false"}
        >
          <div
            class="svg-artboard-box flex items-center justify-center"
            data-bounds={showBounds ? "true" : "false"}
            style="width: {displaySize.width}px; height: {displaySize.height}px;"
          >
            {#key imgKey}
              <img
                bind:this={previewImgEl}
                src={prepared.dataUrl}
                alt={filePath}
                width={displaySize.width}
                height={displaySize.height}
                draggable="false"
                data-testid="svg-preview-img"
                class="block select-none {ctx.isDraggingSplit || isPanning ? 'pointer-events-none' : ''}"
                style="width: {displaySize.width}px; height: {displaySize.height}px;"
                onload={() => {
                  imgLoadError = null;
                }}
                onerror={() => {
                  imgLoadError = "The browser couldn't decode this SVG image.";
                }}
              />
            {/key}
          </div>
        </div>
      {/if}
    </div>
  {/snippet}
</MarkupPreviewShell>

<style>
  .svg-canvas-surface[data-svg-canvas="light"] {
    color-scheme: light;
    background-color: Canvas;
  }
  .svg-canvas-surface[data-svg-canvas="dark"] {
    color-scheme: dark;
    background-color: Canvas;
  }
  .svg-grid-surface {
    background-color: Canvas;
    color-scheme: light;
    background-image:
      linear-gradient(45deg, color-mix(in srgb, CanvasText 9%, transparent) 25%, transparent 25%),
      linear-gradient(-45deg, color-mix(in srgb, CanvasText 9%, transparent) 25%, transparent 25%),
      linear-gradient(45deg, transparent 75%, color-mix(in srgb, CanvasText 9%, transparent) 75%),
      linear-gradient(-45deg, transparent 75%, color-mix(in srgb, CanvasText 9%, transparent) 75%);
    background-size: 16px 16px;
    background-position:
      0 0,
      0 8px,
      8px -8px,
      -8px 0;
  }
  .svg-grid-dark-surface {
    background-color: Canvas;
    color-scheme: dark;
    background-image:
      linear-gradient(45deg, color-mix(in srgb, CanvasText 12%, transparent) 25%, transparent 25%),
      linear-gradient(-45deg, color-mix(in srgb, CanvasText 12%, transparent) 25%, transparent 25%),
      linear-gradient(45deg, transparent 75%, color-mix(in srgb, CanvasText 12%, transparent) 75%),
      linear-gradient(-45deg, transparent 75%, color-mix(in srgb, CanvasText 12%, transparent) 75%);
    background-size: 16px 16px;
    background-position:
      0 0,
      0 8px,
      8px -8px,
      -8px 0;
  }
  .svg-artboard-box[data-bounds="true"] {
    outline: 1px dashed rgb(var(--c-accent) / 0.65);
    outline-offset: 2px;
  }
</style>
