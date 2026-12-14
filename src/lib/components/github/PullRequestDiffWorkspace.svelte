<script lang="ts">
  /**
   * Dedicated remote pull request review workspace composed from Waylode's
   * existing local diff primitives (`DiffFileRail`, `viewedFilesStore`,
   * `stepUnviewedFile`, `buildSplitRows`, and lazy-loaded `ImageDiffViewer`).
   *
   * Remote calls run strictly on explicit user actions:
   * - PR commit diffs (`cmd_github_pr_commit_diff`) load only when a commit is clicked.
   * - Image/SVG/binary blobs (`cmd_github_pr_file_blobs`) load only when an image or binary file is selected.
   * Both are cached in component memory per `(repoPath, number, oid, path)`.
   */
  import {
    Check,
    ChevronLeft,
    ChevronRight,
    Copy,
    FileCode,
    FileDiff,
    GitCommitHorizontal,
    Image as ImageIcon,
    MessageSquarePlus,
    PanelLeftOpen,
    Trash2,
    TriangleAlert,
  } from "@lucide/svelte";
  import { invoke } from "../../ipc/invoke";
  import { createAsyncGuard, type AsyncGuard } from "../../async/guard";
  import { describeFailure } from "../../ui/copy/describeFailure";
  import { shortHash } from "../../format";
  import { splitUnifiedPatch, type UnifiedPatchFile } from "../../diff/unifiedPatch";
  import { buildSplitRows } from "../../diff/rowModel";
  import { stepUnviewedFile, viewedFilesStore } from "../../diff/viewedFiles";
  import type { RailEntry } from "../../diff/fileRail";
  import type { RailTab } from "../../diff/historyRail";
  import type {
    AddReviewCommentInput,
    ReviewComment,
    ReviewCommentSide,
  } from "../../diff/reviewComments";
  import {
    buildPrDiffLines,
    buildPrFileRail,
    formatByteCount,
    isPreviewableImagePath,
    prBlobToPreviewSrc,
    PR_LINE_CHUNK_SIZE,
    PR_MAX_LINES_PER_FILE,
    PR_MAX_RENDERED_LINES_PER_FILE,
    prViewedScopeKey,
    resolveCommitBaseOid,
  } from "../../diff/prWorkspace";
  import type {
    PullRequestCommit,
    PullRequestDiff,
    PullRequestFileBlobs,
  } from "../../github/types";
  import { isSvgFile, type SvgCanvasSurface } from "../../files/svgPreview";
  import { themeStore } from "../../stores/themeStore";
  import Checkbox from "../Checkbox.svelte";
  import DiffFileRail from "../DiffFileRail.svelte";
  import LazyMount from "../LazyMount.svelte";
  import Skeleton from "../Skeleton.svelte";
  import type { ImageDiffCanvas } from "../ImageDiffViewer.svelte";

  const loadImageDiffViewer = () => import("../ImageDiffViewer.svelte");

  interface Props {
    repoPath: string;
    number: number;
    headOid: string;
    baseOid?: string;
    commits?: readonly PullRequestCommit[];
    patch: string;
    truncated?: boolean;
    totalBytes?: number;
    emptyMessage?: string;
    comments?: readonly ReviewComment[];
    onAddComment?: (input: Omit<AddReviewCommentInput, "scopeKey">) => void;
    onRemoveComment?: (id: string) => void;
  }

  let {
    repoPath,
    number,
    headOid,
    baseOid = "",
    commits = [],
    patch,
    truncated = false,
    totalBytes = 0,
    emptyMessage = "No textual file changes in this pull request.",
    comments = [],
    onAddComment,
    onRemoveComment,
  }: Props = $props();

  // --- Rail & view state ----------------------------------------------------
  let railOpen = $state(true);
  let railWidth = $state(256);
  let railTab = $state<RailTab>("files");
  let collapseViewed = $state(false);
  let viewMode = $state<"unified" | "split">("split");
  let ignoreWhitespace = $state(false);
  let svgViewMode = $state<"visual" | "code">("visual");
  let imageCanvasOverride = $state<ImageDiffCanvas | null>(null);
  let copiedPath = $state(false);
  let lineLimits = $state<Record<string, number>>({});

  // --- Commit inspection state (on-demand + session cache) -----------------
  const commitDiffCache = new Map<string, PullRequestDiff>();
  let selectedCommitOid = $state<string | null>(null);
  let commitDiff = $state<PullRequestDiff | null>(null);
  let commitDiffLoading = $state(false);
  let commitDiffError = $state<string | null>(null);
  let commitDiffGuard: AsyncGuard | null = null;

  // --- Image / binary blob state (on-demand + session cache) ---------------
  const fileBlobCache = new Map<string, PullRequestFileBlobs>();
  let activeBlobs = $state<PullRequestFileBlobs | null>(null);
  let blobsLoading = $state(false);
  let blobsError = $state<string | null>(null);
  let blobGuard: AsyncGuard | null = null;
  let blobRetryNonce = $state(0);

  // --- Active file & inline review comment composer ------------------------
  let selectedPath = $state<string | null>(null);
  let draftAnchor = $state<{
    filePath: string;
    lineNumber: number;
    side: ReviewCommentSide;
    snippet: string;
    rowKey: string;
  } | null>(null);
  let draftNote = $state("");

  function failure(verb: string, object: string, cause: unknown): string {
    const copy = describeFailure({ verb, object }, cause);
    return copy.detail ? `${copy.headline} ${copy.detail}` : copy.headline;
  }

  // Reset per-PR selection when switching PRs or head commits.
  $effect(() => {
    void `${repoPath}:${number}:${headOid}`;
    commitDiffGuard?.cancel();
    blobGuard?.cancel();
    selectedCommitOid = null;
    commitDiff = null;
    commitDiffLoading = false;
    commitDiffError = null;
    activeBlobs = null;
    blobsLoading = false;
    blobsError = null;
    lineLimits = {};
    draftAnchor = null;
    draftNote = "";
  });

  // --- Active patch & parsed files -----------------------------------------
  const activePatch = $derived(selectedCommitOid ? (commitDiff?.patch ?? "") : patch);
  const activeTruncated = $derived(selectedCommitOid ? (commitDiff?.truncated ?? false) : truncated);
  const activeTotalBytes = $derived(selectedCommitOid ? (commitDiff?.total_bytes ?? 0) : totalBytes);

  const files = $derived(splitUnifiedPatch(activePatch));
  const rail = $derived(buildPrFileRail(files, activeTruncated));

  const selectedCommit = $derived(
    selectedCommitOid ? (commits.find((c) => c.oid === selectedCommitOid) ?? null) : null,
  );
  const changeLabel = $derived(
    selectedCommit
      ? `${shortHash(selectedCommit.oid)} ${selectedCommit.message_headline || "Commit"}`
      : commits.length > 0
        ? `PR #${number} · ${commits.length} commit${commits.length === 1 ? "" : "s"}`
        : `PR #${number} · ${shortHash(headOid)}`,
  );

  // Resolve the active file (keep user's selection if still present, else first file).
  const activeFile = $derived<UnifiedPatchFile | null>(
    files.find((f) => f.path === selectedPath) ?? files[0] ?? null,
  );
  const activePath = $derived(activeFile?.path ?? null);

  // --- Viewed state (persisted in viewedFilesStore) ------------------------
  const viewedScopeKey = $derived(prViewedScopeKey(repoPath, number, headOid, selectedCommitOid));
  const viewedPaths = $derived(new Set($viewedFilesStore[viewedScopeKey] ?? []));
  const activeFileViewed = $derived(activePath ? viewedPaths.has(activePath) : false);
  const nextUnviewedEntry = $derived(
    stepUnviewedFile(rail, activePath, false, viewedPaths, 1),
  );
  const prevUnviewedEntry = $derived(
    stepUnviewedFile(rail, activePath, false, viewedPaths, -1),
  );

  // --- Comment counts per file for DiffFileRail badges ---------------------
  const commentCounts = $derived.by(() => {
    const counts = new Map<string, number>();
    for (const comment of comments) {
      counts.set(comment.filePath, (counts.get(comment.filePath) ?? 0) + 1);
    }
    return counts;
  });

  // --- Focused file diff model (Unified & Split via buildSplitRows) --------
  const activeLineLimitKey = $derived(
    `${selectedCommitOid ?? "all"}:${activePath ?? ""}`,
  );
  const activeLineLimit = $derived(
    Math.min(lineLimits[activeLineLimitKey] ?? PR_MAX_LINES_PER_FILE, PR_MAX_RENDERED_LINES_PER_FILE),
  );
  const diffLinesResult = $derived(
    activeFile && !activeFile.binary
      ? buildPrDiffLines(activeFile, {
          ignoreWhitespace,
          maxLines: activeLineLimit,
        })
      : { lines: [], totalLines: 0, shownLines: 0 },
  );
  const splitModel = $derived(
    viewMode === "split" ? buildSplitRows(diffLinesResult.lines) : null,
  );
  const remainingLines = $derived(
    Math.max(0, diffLinesResult.totalLines - diffLinesResult.shownLines),
  );
  const canExpandMoreLines = $derived(activeLineLimit < PR_MAX_RENDERED_LINES_PER_FILE);
  const nextLineStep = $derived(
    Math.min(
      PR_LINE_CHUNK_SIZE,
      Math.max(0, PR_MAX_RENDERED_LINES_PER_FILE - diffLinesResult.shownLines),
      remainingLines,
    ),
  );

  // --- Image / SVG / Binary handling ---------------------------------------
  const activeIsImage = $derived(activeFile ? isPreviewableImagePath(activeFile.path) : false);
  const activeIsSvg = $derived(activeFile ? isSvgFile(activeFile.path) : false);
  const showImageViewer = $derived(
    activeIsImage && (!activeIsSvg || svgViewMode === "visual"),
  );
  const needsBlobLoad = $derived(
    Boolean(activeFile && (activeIsImage || activeFile.binary)),
  );
  const effectiveBaseOid = $derived(
    resolveCommitBaseOid(commits, selectedCommitOid, baseOid),
  );
  const effectiveHeadOid = $derived(selectedCommitOid ?? headOid);

  const effectiveImageCanvas = $derived<ImageDiffCanvas>(
    imageCanvasOverride ?? ($themeStore === "dark" ? "dark" : "light"),
  );
  const effectiveSvgCanvas = $derived<SvgCanvasSurface>(
    effectiveImageCanvas === "grid"
      ? $themeStore === "dark"
        ? "dark-grid"
        : "grid"
      : effectiveImageCanvas,
  );

  const resolvedOldImage = $derived(
    activeFile
      ? prBlobToPreviewSrc(activeBlobs?.old, activeFile.oldPath ?? activeFile.path, effectiveSvgCanvas)
      : { src: null, error: null },
  );
  const resolvedNewImage = $derived(
    activeFile
      ? prBlobToPreviewSrc(activeBlobs?.new, activeFile.path, effectiveSvgCanvas)
      : { src: null, error: null },
  );
  const imageStatus = $derived<"loading" | "ready" | "failed">(
    blobsLoading
      ? "loading"
      : blobsError ||
          (!resolvedOldImage.src &&
            !resolvedNewImage.src &&
            (resolvedOldImage.error || resolvedNewImage.error))
        ? "failed"
        : "ready",
  );
  const imageError = $derived<string | null>(
    blobsError ??
      (!blobsLoading && !resolvedOldImage.src && !resolvedNewImage.src
        ? (resolvedNewImage.error ?? resolvedOldImage.error)
        : null),
  );

  $effect(() => {
    const file = activeFile;
    const shouldLoad = needsBlobLoad;
    const bOid = effectiveBaseOid;
    const hOid = effectiveHeadOid;
    const retry = blobRetryNonce;
    void retry;

    blobGuard?.cancel();
    if (!file || !shouldLoad) {
      activeBlobs = null;
      blobsLoading = false;
      blobsError = null;
      return;
    }

    const cacheKey = `${repoPath}:${number}:${bOid}:${hOid}:${file.oldPath ?? ""}:${file.path}`;
    const cached = fileBlobCache.get(cacheKey);
    if (cached && retry === 0) {
      activeBlobs = cached;
      blobsLoading = false;
      blobsError = null;
      return;
    }

    const guard = createAsyncGuard();
    blobGuard = guard;
    blobsLoading = true;
    blobsError = null;

    void invoke<PullRequestFileBlobs>("cmd_github_pr_file_blobs", {
      repoPath,
      baseOid: bOid,
      headOid: hOid,
      path: file.path,
      oldPath: file.oldPath ?? null,
    })
      .then((result) => {
        if (!guard.isLive()) return;
        fileBlobCache.set(cacheKey, result);
        activeBlobs = result;
        blobsLoading = false;
      })
      .catch((error) => {
        if (!guard.isLive()) return;
        activeBlobs = null;
        blobsError = failure("load", file.path, error);
        blobsLoading = false;
      });

    return () => {
      guard.cancel();
    };
  });

  // --- Actions -------------------------------------------------------------
  function openRailEntry(entry: RailEntry) {
    selectedPath = entry.path;
    draftAnchor = null;
    draftNote = "";
  }

  function setViewed(viewed: boolean) {
    if (!activePath) return;
    viewedFilesStore.setViewed(viewedScopeKey, activePath, viewed);
  }

  function jumpUnviewed(delta: 1 | -1) {
    const target = delta === 1 ? nextUnviewedEntry : prevUnviewedEntry;
    if (!target) return;
    selectedPath = target.path;
    draftAnchor = null;
    draftNote = "";
  }

  async function selectCommit(oid: string | null) {
    commitDiffGuard?.cancel();
    draftAnchor = null;
    draftNote = "";
    if (!oid) {
      selectedCommitOid = null;
      commitDiff = null;
      commitDiffLoading = false;
      commitDiffError = null;
      railTab = "files";
      return;
    }

    selectedCommitOid = oid;
    const cacheKey = `${repoPath}:${number}:${oid}`;
    const cached = commitDiffCache.get(cacheKey);
    if (cached) {
      commitDiff = cached;
      commitDiffLoading = false;
      commitDiffError = null;
      railTab = "files";
      return;
    }

    const guard = createAsyncGuard();
    commitDiffGuard = guard;
    commitDiff = null;
    commitDiffLoading = true;
    commitDiffError = null;
    railTab = "files";

    try {
      const next = await invoke<PullRequestDiff>("cmd_github_pr_commit_diff", {
        repoPath,
        number,
        oid,
      });
      if (!guard.isLive()) return;
      commitDiffCache.set(cacheKey, next);
      commitDiff = next;
    } catch (error) {
      if (guard.isLive()) {
        commitDiffError = failure("load", `commit ${shortHash(oid)}`, error);
      }
    } finally {
      if (guard.isLive()) commitDiffLoading = false;
    }
  }

  function retryBlobLoad() {
    if (activeFile) {
      const cacheKey = `${repoPath}:${number}:${effectiveBaseOid}:${effectiveHeadOid}:${activeFile.oldPath ?? ""}:${activeFile.path}`;
      fileBlobCache.delete(cacheKey);
    }
    blobRetryNonce += 1;
  }

  async function copyActivePath() {
    if (!activePath) return;
    try {
      await navigator.clipboard?.writeText(activePath);
      copiedPath = true;
      setTimeout(() => {
        copiedPath = false;
      }, 1400);
    } catch {
      /* clipboard unavailable in headless environment */
    }
  }

  function commentsForLine(filePath: string, lineNumber: number, side: ReviewCommentSide): ReviewComment[] {
    return comments.filter(
      (c) => c.filePath === filePath && c.side === side && lineNumber >= c.startLine && lineNumber <= c.endLine,
    );
  }

  function openComposer(
    filePath: string,
    lineNumber: number,
    side: ReviewCommentSide,
    snippet: string,
    rowKey: string,
  ) {
    draftAnchor = { filePath, lineNumber, side, snippet, rowKey };
    draftNote = "";
  }

  function submitDraftComment() {
    if (!draftAnchor || !onAddComment || !draftNote.trim()) return;
    onAddComment({
      filePath: draftAnchor.filePath,
      startLine: draftAnchor.lineNumber,
      endLine: draftAnchor.lineNumber,
      side: draftAnchor.side,
      snippet: draftAnchor.snippet,
      note: draftNote.trim(),
    });
    draftAnchor = null;
    draftNote = "";
  }

  function formatSignedByteDelta(oldBytes: number, newBytes: number): string {
    const delta = newBytes - oldBytes;
    if (delta === 0) return "0 B";
    const sign = delta > 0 ? "+" : "−";
    return `${sign}${formatByteCount(Math.abs(delta))}`;
  }
</script>

<div class="space-y-2 text-meta" data-testid="pr-diff-workspace">
  {#if activeTruncated}
    <div class="gp-notice text-micro" data-tone="warn" role="status">
      <span>
        {#if activeTotalBytes > 0}
          Diff preview truncated (total size {formatByteCount(activeTotalBytes)}).
        {:else}
          Diff output exceeded the inline preview cap and was truncated.
        {/if}
      </span>
    </div>
  {/if}

  <div class="flex h-[560px] min-h-[380px] max-h-[75vh] w-full overflow-hidden rounded-xl border border-edge bg-background">
    {#if railOpen}
      <div class="flex h-full shrink-0 bg-surface">
        <DiffFileRail
          {rail}
          currentPath={activePath}
          currentIsStaged={false}
          {changeLabel}
          onOpen={openRailEntry}
          onCollapse={() => (railOpen = false)}
          width={railWidth}
          onResize={(next) => (railWidth = next)}
          bind:tab={railTab}
          historyLabel="Commits"
          historyCount={commits.length}
          {viewedPaths}
          bind:collapseViewed
          {commentCounts}
        >
          {#snippet history()}
            <div class="flex min-h-0 flex-1 flex-col overflow-y-auto gp-scroll py-1" data-testid="pr-commits-list">
              <button
                type="button"
                class="flex w-full items-center justify-between gap-2 px-2.5 py-1.5 text-left text-meta hover:bg-surfaceHover {selectedCommitOid === null
                  ? 'bg-accent/10 text-accent font-medium'
                  : 'text-textPrimary'}"
                data-testid="pr-commits-all"
                onclick={() => void selectCommit(null)}
              >
                <span class="flex items-center gap-1.5 min-w-0 truncate">
                  <FileDiff size={12} class="shrink-0" />
                  <span class="truncate">All commits</span>
                </span>
                <span class="shrink-0 font-mono text-micro text-textMuted tabular-nums">
                  {commits.length}
                </span>
              </button>

              {#if commits.length === 0}
                <p class="px-2.5 py-3 text-micro text-textMuted">
                  No individual commit metadata reported for this pull request.
                </p>
              {:else}
                <div class="mt-1 pt-1 space-y-0.5">
                {#each commits as commit (commit.oid)}
                  {@const active = selectedCommitOid === commit.oid}
                  <button
                    type="button"
                    class="flex w-full flex-col gap-0.5 px-2.5 py-1.5 text-left hover:bg-surfaceHover {active
                      ? 'bg-accent/10 text-accent'
                      : 'text-textPrimary'}"
                    data-testid="pr-commit-item"
                    data-commit-oid={commit.oid}
                    onclick={() => void selectCommit(commit.oid)}
                  >
                    <div class="flex items-center gap-1.5 min-w-0">
                      <GitCommitHorizontal size={11} class="shrink-0 text-accent" />
                      <span class="font-mono text-micro text-accent shrink-0">{shortHash(commit.oid)}</span>
                      <span class="truncate text-meta font-medium">{commit.message_headline || "(no message)"}</span>
                    </div>
                    {#if commit.author}
                      <span class="pl-4 text-micro text-textMuted truncate">{commit.author}</span>
                    {/if}
                  </button>
                {/each}
                </div>
              {/if}
            </div>
          {/snippet}
        </DiffFileRail>
      </div>
    {/if}

    <div class="flex min-w-0 flex-1 flex-col bg-background">
      <!-- Compact Focused Diff Toolbar -->
      <div class="flex flex-wrap items-center justify-between gap-2 bg-surface px-3 py-1.5 shrink-0">
        <div class="flex min-w-0 items-center gap-1.5">
          {#if !railOpen}
            <button
              type="button"
              class="gp-icon-btn shrink-0"
              data-size="sm"
              title="Show file list"
              aria-label="Show file list"
              onclick={() => (railOpen = true)}
            >
              <PanelLeftOpen size={13} />
            </button>
          {/if}
          {#if activeFile}
            <span class="truncate font-mono text-micro text-textPrimary" title={activeFile.path} data-testid="pr-active-file-path">
              {#if activeFile.oldPath && activeFile.status === "renamed"}
                {activeFile.oldPath} → {activeFile.path}
              {:else}
                {activeFile.path}
              {/if}
            </span>
            <button
              type="button"
              class="gp-icon-btn shrink-0"
              data-size="sm"
              title={copiedPath ? "Copied path" : "Copy file path"}
              aria-label="Copy file path"
              onclick={() => void copyActivePath()}
            >
              {#if copiedPath}
                <Check size={11} class="text-ok" />
              {:else}
                <Copy size={11} />
              {/if}
            </button>
            {#if activeIsSvg && activeFile.hunks.length > 0}
              <div class="gp-segmented ml-1 p-0.5!" role="group" aria-label="SVG diff display">
                <button
                  type="button"
                  class="gp-seg-btn px-1.5! text-micro flex items-center gap-1"
                  aria-pressed={svgViewMode === "visual"}
                  data-active={svgViewMode === "visual" ? "true" : "false"}
                  onclick={() => (svgViewMode = "visual")}
                >
                  <ImageIcon size={10} />
                  Visual
                </button>
                <button
                  type="button"
                  class="gp-seg-btn px-1.5! text-micro flex items-center gap-1"
                  aria-pressed={svgViewMode === "code"}
                  data-active={svgViewMode === "code" ? "true" : "false"}
                  onclick={() => (svgViewMode = "code")}
                >
                  <FileCode size={10} />
                  Code
                </button>
              </div>
            {/if}
          {:else}
            <span class="text-micro text-textMuted">No file selected</span>
          {/if}
        </div>

        {#if activeFile}
          <div class="flex flex-wrap items-center gap-2 shrink-0">
            {#if !showImageViewer && !activeFile.binary}
              <div class="gp-segmented p-0.5!" role="group" aria-label="Diff layout">
                <button
                  type="button"
                  class="gp-seg-btn px-2! text-micro"
                  aria-pressed={viewMode === "unified"}
                  data-active={viewMode === "unified" ? "true" : "false"}
                  data-testid="pr-mode-unified"
                  onclick={() => (viewMode = "unified")}
                >
                  Unified
                </button>
                <button
                  type="button"
                  class="gp-seg-btn px-2! text-micro"
                  aria-pressed={viewMode === "split"}
                  data-active={viewMode === "split" ? "true" : "false"}
                  data-testid="pr-mode-split"
                  onclick={() => (viewMode = "split")}
                >
                  Split
                </button>
              </div>

              <label class="flex items-center gap-1.5 text-micro text-textMuted cursor-pointer">
                <Checkbox
                  ariaLabel="Ignore whitespace"
                  checked={ignoreWhitespace}
                  onchange={(next) => (ignoreWhitespace = next)}
                />
                <span>Ignore whitespace</span>
              </label>

              <span class="h-4 w-px bg-edge" aria-hidden="true"></span>
            {/if}

            <label class="flex items-center gap-1.5 text-micro text-textPrimary cursor-pointer" data-testid="pr-viewed-toggle">
              <Checkbox
                ariaLabel={`Mark ${activeFile.path} as viewed`}
                checked={activeFileViewed}
                onchange={(next) => setViewed(next)}
              />
              <span>Viewed</span>
            </label>

            <div class="flex items-center gap-1">
              <button
                type="button"
                class="gp-btn flex items-center gap-0.5"
                data-size="sm"
                disabled={!prevUnviewedEntry}
                title="Previous unviewed file"
                data-testid="pr-prev-unviewed"
                onclick={() => jumpUnviewed(-1)}
              >
                <ChevronLeft size={12} />
                Prev
              </button>
              <button
                type="button"
                class="gp-btn flex items-center gap-0.5"
                data-size="sm"
                disabled={!nextUnviewedEntry}
                title="Next unviewed file"
                data-testid="pr-next-unviewed"
                onclick={() => jumpUnviewed(1)}
              >
                Next unviewed
                <ChevronRight size={12} />
              </button>
            </div>
          </div>
        {/if}
      </div>

      <!-- Main Focused Diff Body -->
      <div class="flex-1 min-h-0 overflow-auto gp-scroll select-text">
        {#if commitDiffLoading}
          <div class="p-4">
            <Skeleton variant="text" count={5} />
          </div>
        {:else if commitDiffError}
          <div class="p-4">
            <div class="gp-notice flex items-center justify-between gap-2" data-tone="danger" role="alert">
              <span class="min-w-0 flex-1">{commitDiffError}</span>
              <div class="flex items-center gap-1.5 shrink-0">
                <button
                  type="button"
                  class="gp-btn"
                  data-size="sm"
                  onclick={() => void selectCommit(selectedCommitOid)}
                >
                  Try again
                </button>
                <button
                  type="button"
                  class="gp-btn"
                  data-size="sm"
                  onclick={() => void selectCommit(null)}
                >
                  All commits
                </button>
              </div>
            </div>
          </div>
        {:else if !activeFile}
          <div class="flex h-full items-center justify-center gap-2 p-6 text-textMuted">
            <FileDiff size={15} />
            <span>{emptyMessage}</span>
          </div>
        {:else if showImageViewer}
          <div class="flex h-full flex-col" data-testid="pr-image-diff-pane">
            {#if activeBlobs && (activeBlobs.old.oversized || activeBlobs.new.oversized)}
              <div class="m-3 gp-notice text-micro" data-tone="warn" role="status">
                <TriangleAlert size={13} class="shrink-0" />
                <span>
                  Inline image preview is capped at {formatByteCount(activeBlobs.max_bytes)}.
                  Old: {activeBlobs.old.exists ? formatByteCount(activeBlobs.old.byte_size) : "absent"} ·
                  New: {activeBlobs.new.exists ? formatByteCount(activeBlobs.new.byte_size) : "absent"}.
                </span>
              </div>
            {/if}
            <div class="min-h-0 flex-1 flex">
              <LazyMount
                load={loadImageDiffViewer}
                name="Image diff"
                props={{
                  filePath: activeFile.path,
                  oldSrc: resolvedOldImage.src,
                  newSrc: resolvedNewImage.src,
                  status: imageStatus,
                  error: imageError,
                  oldError: resolvedOldImage.src ? null : resolvedOldImage.error,
                  newError: resolvedNewImage.src ? null : resolvedNewImage.error,
                  canvas: effectiveImageCanvas,
                  onCanvasChange: (next: ImageDiffCanvas) => (imageCanvasOverride = next),
                  onRetry: retryBlobLoad,
                }}
              />
            </div>
          </div>
        {:else if activeFile.binary}
          <div class="p-6" data-testid="pr-binary-metadata">
            <div class="max-w-lg rounded-xl border border-edge bg-surface p-4 space-y-3">
              <div class="flex items-center justify-between gap-2">
                <div class="flex items-center gap-2 min-w-0">
                  <FileDiff size={15} class="shrink-0 text-accent" />
                  <span class="font-mono text-meta text-textPrimary truncate">{activeFile.path}</span>
                </div>
                <span class="gp-chip" data-tone="neutral">{activeFile.status}</span>
              </div>
              {#if blobsLoading}
                <Skeleton variant="text" count={2} />
              {:else if blobsError}
                <div class="gp-notice flex items-center justify-between gap-2" data-tone="danger" role="alert">
                  <span>{blobsError}</span>
                  <button type="button" class="gp-btn shrink-0" data-size="sm" onclick={retryBlobLoad}>Try again</button>
                </div>
              {:else if activeBlobs}
                <dl class="grid grid-cols-2 gap-2 text-micro font-mono">
                  <div class="rounded border border-edge bg-background px-2.5 py-2">
                    <dt class="text-textMuted">Type</dt>
                    <dd class="mt-0.5 text-textPrimary">{activeBlobs.new.exists ? activeBlobs.new.mime : activeBlobs.old.mime}</dd>
                  </div>
                  <div class="rounded border border-edge bg-background px-2.5 py-2">
                    <dt class="text-textMuted">Size delta</dt>
                    <dd class="mt-0.5 text-textPrimary tabular-nums">
                      {formatSignedByteDelta(activeBlobs.old.byte_size, activeBlobs.new.byte_size)}
                    </dd>
                  </div>
                  <div class="rounded border border-edge bg-background px-2.5 py-2">
                    <dt class="text-textMuted">Before</dt>
                    <dd class="mt-0.5 text-textPrimary tabular-nums">
                      {activeBlobs.old.exists ? formatByteCount(activeBlobs.old.byte_size) : "Added (not in base)"}
                    </dd>
                  </div>
                  <div class="rounded border border-edge bg-background px-2.5 py-2">
                    <dt class="text-textMuted">After</dt>
                    <dd class="mt-0.5 text-textPrimary tabular-nums">
                      {activeBlobs.new.exists ? formatByteCount(activeBlobs.new.byte_size) : "Deleted (not in head)"}
                    </dd>
                  </div>
                </dl>
              {:else}
                <p class="text-micro text-textMuted">Binary file changed.</p>
              {/if}
            </div>
          </div>
        {:else if activeFile.hunks.length === 0}
          <div class="p-4 text-micro font-mono text-textMuted">
            No line hunks (mode/rename change only).
          </div>
        {:else if viewMode === "split" && splitModel}
          <div class="font-mono text-micro leading-[19px]" data-testid="pr-split-diff">
            {#each splitModel.rows as row, rowIdx (`split:${activePath}:${rowIdx}`)}
              {#if row.kind === "span"}
                <div class="bg-accent/5 px-3 py-1 text-textMuted select-none">
                  {row.line.content}
                </div>
              {:else}
                {@const left = row.left}
                {@const right = row.right}
                {@const leftNum = left?.oldNo ?? 0}
                {@const rightNum = right?.newNo ?? right?.oldNo ?? 0}
                {@const leftRowKey = `split-l:${activePath}:${rowIdx}`}
                {@const rightRowKey = `split-r:${activePath}:${rowIdx}`}
                {@const leftComments = left && leftNum > 0 && left.type === "del"
                  ? commentsForLine(activeFile.path, leftNum, "old")
                  : []}
                {@const rightSide = right?.type === "add" ? "new" : "ctx"}
                {@const rightComments = right && rightNum > 0
                  ? commentsForLine(activeFile.path, rightNum, rightSide)
                  : []}
                <div class="grid grid-cols-2 gap-px bg-surface">
                  <!-- Left (old) column -->
                  <div
                    class="group flex min-w-0 items-stretch {left?.type === 'del'
                      ? 'bg-danger/10 text-textPrimary'
                      : left
                        ? 'bg-background text-textMuted'
                        : 'bg-surface/40 text-textMuted'}"
                  >
                    {#if onAddComment && left && leftNum > 0 && left.type !== "meta"}
                      <button
                        type="button"
                        class="w-5 shrink-0 flex items-center justify-center opacity-0 group-hover:opacity-100 focus:opacity-100 text-accent hover:bg-accent/15"
                        aria-label={`Comment on ${activeFile.path}:${leftNum} (old)`}
                        title={`Add review comment at ${activeFile.path}:${leftNum} (old)`}
                        data-testid="pr-split-left-comment-btn"
                        onclick={() =>
                          openComposer(
                            activeFile.path,
                            leftNum,
                            "old",
                            `${left.type === "del" ? "-" : " "} ${left.content}`,
                            leftRowKey,
                          )}
                      >
                        <MessageSquarePlus size={11} />
                      </button>
                    {:else}
                      <span class="w-5 shrink-0" aria-hidden="true"></span>
                    {/if}
                    <span class="w-10 shrink-0 pr-2 text-right tabular-nums select-none opacity-60">
                      {left?.oldNo ?? ""}
                    </span>
                    <span class="w-4 shrink-0 text-center select-none {left?.type === 'del' ? 'text-danger' : ''}">
                      {left?.type === "del" ? "-" : " "}
                    </span>
                    <span class="min-w-0 flex-1 whitespace-pre overflow-x-auto pr-2">{left?.content ?? ""}</span>
                  </div>

                  <!-- Right (new) column -->
                  <div
                    class="group flex min-w-0 items-stretch {right?.type === 'add'
                      ? 'bg-ok/10 text-textPrimary'
                      : right
                        ? 'bg-background text-textMuted'
                        : 'bg-surface/40 text-textMuted'}"
                  >
                    {#if onAddComment && right && rightNum > 0 && right.type !== "meta"}
                      <button
                        type="button"
                        class="w-5 shrink-0 flex items-center justify-center opacity-0 group-hover:opacity-100 focus:opacity-100 text-accent hover:bg-accent/15"
                        aria-label={`Comment on ${activeFile.path}:${rightNum}`}
                        title={`Add review comment at ${activeFile.path}:${rightNum}`}
                        data-testid="pr-split-right-comment-btn"
                        onclick={() =>
                          openComposer(
                            activeFile.path,
                            rightNum,
                            rightSide,
                            `${right.type === "add" ? "+" : " "} ${right.content}`,
                            rightRowKey,
                          )}
                      >
                        <MessageSquarePlus size={11} />
                      </button>
                    {:else}
                      <span class="w-5 shrink-0" aria-hidden="true"></span>
                    {/if}
                    <span class="w-10 shrink-0 pr-2 text-right tabular-nums select-none opacity-60">
                      {right?.newNo ?? ""}
                    </span>
                    <span class="w-4 shrink-0 text-center select-none {right?.type === 'add' ? 'text-ok' : ''}">
                      {right?.type === "add" ? "+" : " "}
                    </span>
                    <span class="min-w-0 flex-1 whitespace-pre overflow-x-auto pr-2">{right?.content ?? ""}</span>
                  </div>
                </div>

                {#each [...leftComments, ...rightComments] as c (c.id)}
                  {@render inlineCommentCard(c)}
                {/each}

                {#if draftAnchor?.rowKey === leftRowKey || draftAnchor?.rowKey === rightRowKey}
                  {@render commentComposer()}
                {/if}
              {/if}
            {/each}
          </div>
        {:else}
          <div class="font-mono text-micro leading-[19px]" data-testid="pr-unified-diff">
            {#each diffLinesResult.lines as line, lineIdx (`uni:${activePath}:${lineIdx}`)}
              {#if line.type === "hdr"}
                <div class="bg-accent/5 px-3 py-1 text-textMuted select-none">
                  {line.content}
                </div>
              {:else}
                {@const side = line.type === "del" ? "old" : line.type === "add" ? "new" : "ctx"}
                {@const lineNum = side === "old" ? (line.oldNo ?? 0) : (line.newNo ?? line.oldNo ?? 0)}
                {@const rowKey = `uni:${activePath}:${lineIdx}`}
                {@const lineComments = lineNum > 0 ? commentsForLine(activeFile.path, lineNum, side) : []}
                <div
                  class="group flex items-stretch whitespace-pre {line.type === 'add'
                    ? 'bg-ok/10 text-textPrimary'
                    : line.type === 'del'
                      ? 'bg-danger/10 text-textPrimary'
                      : line.type === 'meta'
                        ? 'text-textMuted italic'
                        : 'text-textMuted'}"
                >
                  {#if onAddComment && lineNum > 0 && line.type !== "meta"}
                    <button
                      type="button"
                      class="w-5 shrink-0 flex items-center justify-center opacity-0 group-hover:opacity-100 focus:opacity-100 text-accent hover:bg-accent/15"
                      aria-label={`Comment on ${activeFile.path}:${lineNum}`}
                      title={`Add review comment at ${activeFile.path}:${lineNum}`}
                      data-testid="pr-unified-comment-btn"
                      onclick={() =>
                        openComposer(
                          activeFile.path,
                          lineNum,
                          side,
                          `${line.type === "add" ? "+" : line.type === "del" ? "-" : " "} ${line.content}`,
                          rowKey,
                        )}
                    >
                      <MessageSquarePlus size={11} />
                    </button>
                  {:else}
                    <span class="w-5 shrink-0" aria-hidden="true"></span>
                  {/if}
                  <span class="w-10 shrink-0 px-1.5 text-right tabular-nums select-none opacity-60">{line.oldNo ?? ""}</span>
                  <span class="w-10 shrink-0 pr-2 pl-1.5 text-right tabular-nums select-none opacity-60">{line.newNo ?? ""}</span>
                  <span class="w-5 shrink-0 text-center select-none {line.type === 'add' ? 'text-ok' : line.type === 'del' ? 'text-danger' : ''}">
                    {line.type === "add" ? "+" : line.type === "del" ? "-" : line.type === "meta" ? "\\" : " "}
                  </span>
                  <span class="px-1.5 flex-1">{line.content}</span>
                </div>

                {#each lineComments as c (c.id)}
                  {@render inlineCommentCard(c)}
                {/each}

                {#if draftAnchor?.rowKey === rowKey}
                  {@render commentComposer()}
                {/if}
              {/if}
            {/each}
          </div>
        {/if}

        {#if activeFile && !showImageViewer && !activeFile.binary && remainingLines > 0}
          <div class="flex items-center justify-between gap-2 bg-surface px-3 py-2 text-micro text-textMuted">
            {#if canExpandMoreLines}
              <span>Showing first {diffLinesResult.shownLines} of {diffLinesResult.totalLines} lines in {activeFile.path}</span>
              <button
                type="button"
                class="gp-btn shrink-0"
                data-size="sm"
                onclick={() => {
                  lineLimits = {
                    ...lineLimits,
                    [activeLineLimitKey]: Math.min(
                      PR_MAX_RENDERED_LINES_PER_FILE,
                      diffLinesResult.shownLines + PR_LINE_CHUNK_SIZE,
                    ),
                  };
                }}
              >
                Show {nextLineStep} more
              </button>
            {:else}
              <span>
                Showing first {diffLinesResult.shownLines} of {diffLinesResult.totalLines} lines in {activeFile.path}
                (capped at {PR_MAX_RENDERED_LINES_PER_FILE} lines)
              </span>
            {/if}
          </div>
        {/if}
      </div>
    </div>
  </div>
</div>

{#snippet inlineCommentCard(c: ReviewComment)}
  <div
    class="mx-4 my-1.5 flex items-start justify-between gap-2 rounded-lg border border-accent/35 bg-accent/10 px-3 py-2 font-sans text-micro text-textPrimary"
    data-testid="pr-inline-comment"
  >
    <div class="min-w-0 flex-1">
      <div class="flex items-center gap-2">
        <span class="font-mono text-accent">
          {c.filePath}:{c.startLine}{c.endLine > c.startLine ? `-${c.endLine}` : ""}
        </span>
        <span class="gp-chip" data-tone="neutral">{c.side}</span>
      </div>
      <p class="mt-1 whitespace-pre-wrap break-words">{c.note}</p>
    </div>
    {#if onRemoveComment}
      <button
        type="button"
        class="gp-icon-btn text-textMuted hover:text-danger shrink-0"
        data-size="sm"
        aria-label="Remove review comment"
        onclick={() => onRemoveComment?.(c.id)}
      >
        <Trash2 size={11} />
      </button>
    {/if}
  </div>
{/snippet}

{#snippet commentComposer()}
  {#if draftAnchor}
    <div
      class="mx-4 my-1.5 rounded-lg border border-accent/35 bg-surface p-2.5 font-sans space-y-1.5"
      data-testid="pr-comment-composer"
    >
      <div class="text-micro font-mono text-textMuted">
        Comment on {draftAnchor.filePath}:{draftAnchor.lineNumber} ({draftAnchor.side})
      </div>
      <textarea
        class="gp-field-multi w-full min-h-14 text-xs"
        placeholder="Write review note for the agent…"
        aria-label={`Review note for ${draftAnchor.filePath}:${draftAnchor.lineNumber}`}
        bind:value={draftNote}
        onkeydown={(e) => {
          if ((e.metaKey || e.ctrlKey) && e.key === "Enter") {
            e.preventDefault();
            submitDraftComment();
          } else if (e.key === "Escape") {
            e.preventDefault();
            draftAnchor = null;
          }
        }}
      ></textarea>
      <div class="flex items-center justify-end gap-1.5">
        <button
          type="button"
          class="gp-btn"
          data-size="sm"
          data-variant="ghost"
          onclick={() => (draftAnchor = null)}
        >
          Cancel
        </button>
        <button
          type="button"
          class="gp-btn"
          data-size="sm"
          data-variant="primary"
          disabled={!draftNote.trim()}
          onclick={submitDraftComment}
        >
          Add comment
        </button>
      </div>
    </div>
  {/if}
{/snippet}
