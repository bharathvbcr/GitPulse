<script lang="ts">
  import { ChevronDown, ChevronRight, FileDiff, Filter, MessageSquarePlus, Trash2 } from "@lucide/svelte";
  import { splitUnifiedPatch, type UnifiedFileStatus, type UnifiedPatchFile } from "../diff/unifiedPatch";
  import type { AddReviewCommentInput, ReviewComment, ReviewCommentSide } from "../diff/reviewComments";

  export interface UnifiedManifestFile {
    path: string;
    status: string;
    oldPath?: string | null;
    additions: number;
    deletions: number;
    bytes: number;
    binary: boolean;
    available: boolean;
    truncated: boolean;
  }

  export interface LoadedFilePatchResult {
    patch: string;
    truncated: boolean;
    totalBytes: number;
  }

  interface DisplayDiffFile {
    path: string;
    oldPath: string | null;
    status: UnifiedFileStatus;
    additions: number;
    deletions: number;
    binary: boolean;
    available: boolean;
    truncated: boolean;
    bytes: number;
    parsed: UnifiedPatchFile | null;
  }

  interface Props {
    patch?: string;
    manifestFiles?: readonly UnifiedManifestFile[];
    loadFilePatch?: (path: string) => Promise<LoadedFilePatchResult>;
    githubUrl?: string;
    truncated?: boolean;
    truncationReason?: string | null;
    redacted?: boolean;
    totalBytes?: number;
    emptyMessage?: string;
    defaultExpandLimit?: number;
    comments?: readonly ReviewComment[];
    onAddComment?: (input: Omit<AddReviewCommentInput, "scopeKey">) => void;
    onRemoveComment?: (id: string) => void;
  }

  let {
    patch = "",
    manifestFiles,
    loadFilePatch,
    githubUrl,
    truncated = false,
    truncationReason = null,
    redacted = false,
    totalBytes,
    emptyMessage = "No textual changes in this diff.",
    defaultExpandLimit = 6,
    comments = [],
    onAddComment,
    onRemoveComment,
  }: Props = $props();

  let draftAnchor = $state<{
    filePath: string;
    lineNumber: number;
    side: ReviewCommentSide;
    snippet: string;
    rowKey: string;
  } | null>(null);
  let draftNote = $state("");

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

  function commentsForLine(filePath: string, lineNumber: number, side: ReviewCommentSide): ReviewComment[] {
    return comments.filter(
      (c) => c.filePath === filePath && c.side === side && lineNumber >= c.startLine && lineNumber <= c.endLine,
    );
  }

  function fileCommentCount(filePath: string): number {
    return comments.filter((c) => c.filePath === filePath).length;
  }

  function normalizeStatus(status: string, binary: boolean): UnifiedFileStatus {
    if (binary) return "binary";
    if (status === "added" || status === "deleted" || status === "renamed" || status === "binary") {
      return status;
    }
    return "modified";
  }

  const isManifestMode = $derived(manifestFiles !== undefined);

  let loadedPatches = $state<Record<string, { file: UnifiedPatchFile | null; truncated: boolean; totalBytes: number }>>({});
  let loadingPaths = $state<Record<string, boolean>>({});
  let loadErrors = $state<Record<string, string>>({});
  let manifestGeneration = 0;

  const parsedMonolithicFiles = $derived(isManifestMode ? [] : splitUnifiedPatch(patch));

  const displayFiles = $derived.by<DisplayDiffFile[]>(() => {
    if (manifestFiles !== undefined) {
      return manifestFiles.map((mf) => {
        const loaded = loadedPatches[mf.path];
        return {
          path: mf.path,
          oldPath: mf.oldPath ?? null,
          status: normalizeStatus(mf.status, mf.binary),
          additions: mf.additions,
          deletions: mf.deletions,
          binary: mf.binary,
          available: mf.available,
          truncated: loaded?.truncated ?? mf.truncated,
          bytes: loaded?.totalBytes ?? mf.bytes,
          parsed: loaded?.file ?? null,
        };
      });
    }
    return parsedMonolithicFiles.map((file) => ({
      path: file.path,
      oldPath: file.oldPath,
      status: file.status,
      additions: file.additions,
      deletions: file.deletions,
      binary: file.binary,
      available: true,
      truncated: false,
      bytes: 0,
      parsed: file,
    }));
  });

  let fileFilter = $state("");
  const indexedFiles = $derived.by(() => {
    const query = fileFilter.trim().toLowerCase();
    return displayFiles
      .map((file, idx) => ({ file, key: `${idx}:${file.path}` }))
      .filter(({ file }) => {
        if (!query) return true;
        return (
          file.path.toLowerCase().includes(query) ||
          (file.oldPath?.toLowerCase().includes(query) ?? false)
        );
      });
  });

  const totals = $derived.by(() => {
    let additions = 0;
    let deletions = 0;
    for (const file of displayFiles) {
      additions += file.additions;
      deletions += file.deletions;
    }
    return { additions, deletions };
  });

  let expandedMap = $state<Record<string, boolean>>({});
  let lineLimits = $state<Record<string, number>>({});

  const MAX_LINES_PER_FILE = 400;
  const LINE_CHUNK_SIZE = 400;
  const MAX_RENDERED_LINES_PER_FILE = 2000;

  function formatByteCount(bytes: number): string {
    if (bytes < 1024) return `${bytes} B`;
    if (bytes < 1024 * 1024) return `${Math.round(bytes / 1024)} KB`;
    return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
  }

  $effect(() => {
    if (manifestFiles !== undefined) {
      void manifestFiles;
      manifestGeneration += 1;
      expandedMap = {};
      loadedPatches = {};
      loadingPaths = {};
      loadErrors = {};
      lineLimits = {};
      fileFilter = "";
      return;
    }
    const initial: Record<string, boolean> = {};
    const expandAll = parsedMonolithicFiles.length <= defaultExpandLimit;
    for (let i = 0; i < parsedMonolithicFiles.length; i += 1) {
      initial[`${i}:${parsedMonolithicFiles[i].path}`] = expandAll || i < 2;
    }
    expandedMap = initial;
    lineLimits = {};
    fileFilter = "";
  });

  function isExpanded(key: string): boolean {
    if (key in expandedMap) return expandedMap[key];
    if (isManifestMode) return false;
    const sep = key.indexOf(":");
    const index = sep > 0 ? Number(key.slice(0, sep)) : -1;
    return parsedMonolithicFiles.length <= defaultExpandLimit || (index >= 0 && index < 2);
  }

  async function ensureFileLoaded(path: string, available: boolean) {
    if (!isManifestMode || !loadFilePatch || !available) return;
    if (path in loadedPatches || loadingPaths[path]) return;
    const gen = manifestGeneration;
    loadingPaths = { ...loadingPaths, [path]: true };
    if (path in loadErrors) {
      const nextErrors = { ...loadErrors };
      delete nextErrors[path];
      loadErrors = nextErrors;
    }
    try {
      const res = await loadFilePatch(path);
      if (gen !== manifestGeneration) return;
      const parsedList = splitUnifiedPatch(res.patch);
      loadedPatches = {
        ...loadedPatches,
        [path]: {
          file: parsedList[0] ?? null,
          truncated: res.truncated,
          totalBytes: res.totalBytes,
        },
      };
    } catch (error) {
      if (gen !== manifestGeneration) return;
      loadErrors = {
        ...loadErrors,
        [path]: error instanceof Error ? error.message : String(error),
      };
    } finally {
      if (gen === manifestGeneration) {
        const nextLoading = { ...loadingPaths };
        delete nextLoading[path];
        loadingPaths = nextLoading;
      }
    }
  }

  function toggleFile(key: string, path: string, available: boolean) {
    const nextOpen = !isExpanded(key);
    expandedMap = { ...expandedMap, [key]: nextOpen };
    if (nextOpen && isManifestMode && available) {
      void ensureFileLoaded(path, available);
    }
  }

  function setAllExpanded(open: boolean) {
    const next: Record<string, boolean> = {};
    for (let i = 0; i < displayFiles.length; i += 1) {
      const file = displayFiles[i];
      next[`${i}:${file.path}`] = open;
      if (open && isManifestMode && file.available) {
        void ensureFileLoaded(file.path, file.available);
      }
    }
    expandedMap = next;
  }

  function statusTone(status: UnifiedFileStatus): string {
    switch (status) {
      case "added":
        return "ok";
      case "deleted":
        return "danger";
      case "renamed":
        return "accent";
      default:
        return "neutral";
    }
  }
</script>

<div class="space-y-2 text-meta">
  {#if redacted || truncated}
    <div class="flex flex-wrap items-center gap-2 rounded border border-warn/35 bg-warn/10 px-2.5 py-1.5 text-micro text-text">
      {#if redacted}
        <span>Potential secrets/env values were redacted before rendering this diff.</span>
      {/if}
      {#if truncated}
        <span>
          {#if truncationReason}
            {truncationReason}
          {:else if totalBytes && totalBytes > 0}
            Diff preview truncated (total size {formatByteCount(totalBytes)}).
          {:else}
            Diff output exceeded the inline preview cap and was truncated.
          {/if}
        </span>
        {#if githubUrl}
          <a
            href={githubUrl}
            target="_blank"
            rel="noopener noreferrer"
            class="underline text-accent shrink-0"
            data-testid="unified-diff-github-link"
          >
            Open on GitHub
          </a>
        {/if}
      {/if}
    </div>
  {/if}

  {#if displayFiles.length === 0}
    <div class="flex items-center gap-2 rounded border border-border px-3 py-3 text-textMuted">
      <FileDiff size={14} />
      <span>{emptyMessage}</span>
    </div>
  {:else}
    <div class="flex flex-wrap items-center justify-between gap-2 text-micro font-mono text-textMuted">
      <span>
        {displayFiles.length} {displayFiles.length === 1 ? "file" : "files"} ·
        <span class="text-ok">+{totals.additions}</span>
        <span class="mx-0.5">/</span>
        <span class="text-danger">−{totals.deletions}</span>
      </span>
      {#if displayFiles.length > 1}
        <span class="flex items-center gap-1">
          <button type="button" class="gp-btn" data-size="sm" onclick={() => setAllExpanded(true)}>
            Expand all
          </button>
          <button type="button" class="gp-btn" data-size="sm" onclick={() => setAllExpanded(false)}>
            Collapse all
          </button>
        </span>
      {/if}
    </div>

    {#if displayFiles.length > 4}
      <div class="flex items-center gap-1.5 rounded border border-border/65 bg-background px-2 py-1">
        <Filter size={11} class="shrink-0 text-textMuted" />
        <input
          bind:value={fileFilter}
          type="text"
          placeholder="Filter files…"
          aria-label="Filter changed files"
          class="flex-1 min-w-0 bg-transparent text-micro text-text outline-none placeholder:text-textMuted"
        />
      </div>
    {/if}

    <div class="space-y-1.5">
      {#each indexedFiles as { file, key } (key)}
        {@const open = isExpanded(key)}
        {@const isLoadingFile = Boolean(loadingPaths[file.path])}
        {@const fileError = loadErrors[file.path]}
        <div class="rounded border border-border bg-background overflow-hidden">
          <button
            type="button"
            class="w-full flex items-center justify-between gap-2 px-2.5 py-1.5 text-left hover:bg-background/80 transition-colors"
            aria-expanded={open}
            onclick={() => toggleFile(key, file.path, file.available)}
          >
            <span class="flex items-center gap-1.5 min-w-0 font-mono text-micro text-text">
              {#if open}
                <ChevronDown size={13} class="shrink-0 text-textMuted" />
              {:else}
                <ChevronRight size={13} class="shrink-0 text-textMuted" />
              {/if}
              <span class="truncate">
                {#if file.oldPath && file.status === "renamed"}
                  {file.oldPath} → {file.path}
                {:else}
                  {file.path}
                {/if}
              </span>
            </span>
            <span class="flex items-center gap-2 shrink-0 font-mono text-micro">
              {#if fileCommentCount(file.path) > 0}
                <span class="gp-chip" data-tone="accent" data-testid="unified-file-comment-count">
                  {fileCommentCount(file.path)} note{fileCommentCount(file.path) === 1 ? "" : "s"}
                </span>
              {/if}
              {#if !file.available}
                <span class="gp-chip" data-tone="warn" data-testid="unified-file-unavailable-chip">GitHub only</span>
              {:else if file.truncated}
                <span class="gp-chip" data-tone="warn" data-testid="unified-file-truncated-chip">truncated</span>
              {/if}
              {#if file.status !== "modified"}
                <span class="gp-chip" data-tone={statusTone(file.status)}>{file.status}</span>
              {/if}
              {#if !file.binary}
                <span class="text-ok">+{file.additions}</span>
                <span class="text-danger">−{file.deletions}</span>
              {/if}
            </span>
          </button>

          {#if open}
            {#if !file.available}
              <div class="px-3 py-2 flex flex-wrap items-center justify-between gap-2 text-micro text-textMuted" data-testid="unified-file-unavailable-notice">
                <span>This file's diff is unavailable inline due to size limits.</span>
                {#if githubUrl}
                  <a
                    href={githubUrl}
                    target="_blank"
                    rel="noopener noreferrer"
                    class="underline text-accent shrink-0"
                  >
                    View on GitHub
                  </a>
                {/if}
              </div>
            {:else if isLoadingFile}
              <div class="px-3 py-2 text-micro font-mono text-textMuted" data-testid="unified-file-loading">
                Loading diff for {file.path}…
              </div>
            {:else if fileError}
              <div class="px-3 py-2 flex items-center justify-between gap-2 text-micro text-danger" data-testid="unified-file-error">
                <span class="min-w-0 flex-1">{fileError}</span>
                <button
                  type="button"
                  class="gp-btn shrink-0"
                  data-size="sm"
                  onclick={() => void ensureFileLoaded(file.path, file.available)}
                >
                  Try again
                </button>
              </div>
            {:else if file.binary || file.parsed?.binary}
              <div class="px-3 py-2 text-micro font-mono text-textMuted">
                Binary file differs.
              </div>
            {:else if !file.parsed || file.parsed.hunks.length === 0}
              <div class="px-3 py-2 text-micro font-mono text-textMuted">
                No line hunks (mode/rename change only).
              </div>
            {:else}
              {#if file.truncated}
                <div class="mx-2.5 mt-1.5 flex flex-wrap items-center justify-between gap-2 rounded border border-warn/35 bg-warn/10 px-2.5 py-1 text-micro text-text" data-testid="unified-file-truncated-banner">
                  <span>
                    File diff truncated to the per-file inline preview limit{#if file.bytes > 0} ({formatByteCount(file.bytes)} total){/if}.
                  </span>
                  {#if githubUrl}
                    <a
                      href={githubUrl}
                      target="_blank"
                      rel="noopener noreferrer"
                      class="underline text-accent shrink-0"
                    >
                      Open on GitHub
                    </a>
                  {/if}
                </div>
              {/if}
              {@const hunks = file.parsed.hunks}
              {@const requestedLimit = lineLimits[key] ?? MAX_LINES_PER_FILE}
              {@const limit = Math.min(requestedLimit, MAX_RENDERED_LINES_PER_FILE)}
              {@const totalLines = hunks.reduce((acc, h) => acc + h.lines.length, 0)}
              {@const shownLines = Math.min(limit, totalLines)}
              {@const remaining = Math.max(0, totalLines - shownLines)}
              {@const canExpandMore = limit < MAX_RENDERED_LINES_PER_FILE}
              {@const nextStep = Math.min(LINE_CHUNK_SIZE, Math.max(0, MAX_RENDERED_LINES_PER_FILE - shownLines), remaining)}
              <div class="overflow-x-auto font-mono text-micro leading-[18px] pb-1">
                {#each hunks as hunk, hunkIdx (hunkIdx)}
                  {@const priorLines = hunks.slice(0, hunkIdx).reduce((acc, h) => acc + h.lines.length, 0)}
                  {#if priorLines < limit}
                    <div class="bg-accent/5 text-textMuted px-2.5 py-0.5 select-none">
                      {hunk.header}
                    </div>
                    {#each hunk.lines.slice(0, Math.max(0, limit - priorLines)) as line, lineIdx (lineIdx)}
                      {@const side = line.kind === "del" ? "old" : line.kind === "add" ? "new" : "ctx"}
                      {@const lineNum = side === "old" ? (line.oldLine ?? 0) : (line.newLine ?? line.oldLine ?? 0)}
                      {@const rowKey = `${key}:${hunkIdx}:${lineIdx}`}
                      {@const lineComments = lineNum > 0 ? commentsForLine(file.path, lineNum, side) : []}
                      <div
                        class="group flex items-stretch whitespace-pre {line.kind === 'add'
                          ? 'bg-ok/10 text-text'
                          : line.kind === 'del'
                            ? 'bg-danger/10 text-text'
                            : line.kind === 'meta'
                              ? 'text-textMuted italic'
                              : 'text-textMuted'}"
                      >
                        {#if onAddComment && lineNum > 0 && line.kind !== "meta"}
                          <button
                            type="button"
                            class="w-5 shrink-0 flex items-center justify-center opacity-0 group-hover:opacity-100 focus:opacity-100 text-accent hover:bg-accent/15"
                            aria-label={`Comment on ${file.path}:${lineNum}`}
                            title={`Add review comment at ${file.path}:${lineNum}`}
                            data-testid="unified-line-comment-btn"
                            onclick={() => {
                              draftAnchor = {
                                filePath: file.path,
                                lineNumber: lineNum,
                                side,
                                snippet: `${line.kind === "add" ? "+" : line.kind === "del" ? "-" : " "} ${line.text}`,
                                rowKey,
                              };
                              draftNote = "";
                            }}
                          >
                            <MessageSquarePlus size={11} />
                          </button>
                        {/if}
                        <span class="w-10 shrink-0 px-1.5 text-right select-none opacity-60">{line.oldLine ?? ""}</span>
                        <span class="w-10 shrink-0 pr-2 pl-1.5 text-right select-none opacity-60">{line.newLine ?? ""}</span>
                        <span class="w-5 shrink-0 text-center select-none">{line.kind === "add" ? "+" : line.kind === "del" ? "-" : line.kind === "meta" ? "\\" : " "}</span>
                        <span class="px-1.5 flex-1">{line.text}</span>
                      </div>
                      {#each lineComments as c (c.id)}
                        <div class="mx-4 my-1 flex items-start justify-between gap-2 rounded border border-accent/35 bg-accent/10 px-2.5 py-1.5 font-sans text-micro text-textPrimary" data-testid="unified-inline-comment">
                          <div class="min-w-0 flex-1">
                            <span class="font-mono text-accent">{c.filePath}:{c.startLine}{c.endLine > c.startLine ? `-${c.endLine}` : ""}</span>
                            <p class="mt-0.5 whitespace-pre-wrap break-words">{c.note}</p>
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
                      {/each}
                      {#if draftAnchor?.rowKey === rowKey}
                        <div class="mx-4 my-1 rounded border border-accent/35 bg-surface p-2 font-sans space-y-1.5" data-testid="unified-comment-composer">
                          <div class="text-micro font-mono text-textMuted">
                            Comment on {draftAnchor.filePath}:{draftAnchor.lineNumber}
                          </div>
                          <textarea
                            class="gp-field-multi w-full min-h-12 text-xs"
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
                            <button type="button" class="gp-btn" data-size="sm" data-variant="ghost" onclick={() => (draftAnchor = null)}>Cancel</button>
                            <button type="button" class="gp-btn" data-size="sm" data-variant="primary" disabled={!draftNote.trim()} onclick={submitDraftComment}>Add comment</button>
                          </div>
                        </div>
                      {/if}
                    {/each}
                  {/if}
                {/each}
                {#if remaining > 0}
                  <div class="px-2.5 py-1.5 flex items-center justify-between gap-2 text-micro text-textMuted">
                    {#if canExpandMore}
                      <span>Showing first {shownLines} of {totalLines} lines in {file.path}</span>
                      <button
                        type="button"
                        class="gp-btn shrink-0"
                        data-size="sm"
                        onclick={() => (lineLimits = { ...lineLimits, [key]: Math.min(MAX_RENDERED_LINES_PER_FILE, shownLines + LINE_CHUNK_SIZE) })}
                      >
                        Show {nextStep} more
                      </button>
                    {:else}
                      <span>Showing first {shownLines} of {totalLines} lines in {file.path} (capped at {MAX_RENDERED_LINES_PER_FILE} lines)</span>
                    {/if}
                  </div>
                {/if}
              </div>
            {/if}
          {/if}
        </div>
      {/each}
    </div>
  {/if}
</div>
