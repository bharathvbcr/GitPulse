<script lang="ts">
  import {
    CheckCircle2,
    ChevronDown,
    ChevronRight,
    ChevronsUpDown,
    FileDiff,
    Filter,
    MessageSquare,
    MessageSquarePlus,
    Trash2,
  } from "@lucide/svelte";
  import { splitUnifiedPatch, type UnifiedDiffLine, type UnifiedFileStatus, type UnifiedPatchFile } from "../diff/unifiedPatch";
  import type { AddReviewCommentInput, ReviewComment, ReviewCommentSide } from "../diff/reviewComments";
  import type { PrChangedFile, PrReviewThread } from "../github/types";

  interface DraftSyncBadge {
    status: string;
    error: string | null;
  }

  interface Props {
    patch?: string;
    truncated?: boolean;
    redacted?: boolean;
    totalBytes?: number;
    emptyMessage?: string;
    defaultExpandLimit?: number;
    comments?: readonly ReviewComment[];
    onAddComment?: (input: Omit<AddReviewCommentInput, "scopeKey">) => void;
    onRemoveComment?: (id: string) => void;
    /** Optional per-file index for lazy PR diffs (replaces monolithic 512 KiB patch). */
    lazyFiles?: readonly PrChangedFile[];
    /** Per-file loaded unified patches keyed by file path. */
    loadedPatches?: Readonly<Record<string, string>>;
    /** Files currently loading their per-file patch. */
    loadingFiles?: Readonly<Record<string, boolean>>;
    /** Per-file patch load errors keyed by file path. */
    fileErrors?: Readonly<Record<string, string>>;
    /** Invoked when a lazy file is expanded and its patch has not yet been fetched. */
    onRequestFilePatch?: (file: PrChangedFile) => void;
    /** Set of file paths marked viewed in the SQLite review session. */
    viewedFiles?: ReadonlySet<string>;
    /** Toggle per-file viewed state in the SQLite review session. */
    onToggleFileViewed?: (filePath: string, viewed: boolean) => void;
    /** Sync status metadata per draft comment id. */
    draftSyncStatuses?: Readonly<Record<string, DraftSyncBadge>>;
    /** Remote GitHub PR conversation threads anchored to files/lines. */
    threads?: readonly PrReviewThread[];
    /** Reply to a GitHub review thread. */
    onReplyThread?: (threadId: string, body: string) => Promise<void> | void;
    /** Resolve or reopen a GitHub review thread. */
    onResolveThread?: (threadId: string, resolve: boolean) => Promise<void> | void;
    /** Expand context lines around a hunk (1-indexed inclusive new-file line range). */
    onExpandContext?: (filePath: string, startLine: number, endLine: number) => Promise<string[]>;
    /** Allows chunked expansion past MAX_RENDERED_LINES_PER_FILE for on-demand per-file PR diffs. */
    unlimitedLines?: boolean;
  }

  let {
    patch = "",
    truncated = false,
    redacted = false,
    totalBytes,
    emptyMessage = "No textual changes in this diff.",
    defaultExpandLimit = 6,
    comments = [],
    onAddComment,
    onRemoveComment,
    lazyFiles,
    loadedPatches = {},
    loadingFiles = {},
    fileErrors = {},
    onRequestFilePatch,
    viewedFiles,
    onToggleFileViewed,
    draftSyncStatuses = {},
    threads = [],
    onReplyThread,
    onResolveThread,
    onExpandContext,
    unlimitedLines = false,
  }: Props = $props();

  let draftAnchor = $state<{
    filePath: string;
    lineNumber: number;
    side: ReviewCommentSide;
    snippet: string;
    rowKey: string;
  } | null>(null);
  let draftNote = $state("");
  let threadReplies = $state<Record<string, string>>({});
  let expandedContext = $state<Record<string, UnifiedDiffLine[]>>({});
  let expandingContext = $state<Record<string, boolean>>({});
  let contextErrors = $state<Record<string, string>>({});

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

  function syncBadgeLabel(status: string): string {
    switch (status) {
      case "pending_synced":
        return "Pending on GitHub";
      case "outdated":
        return "Outdated";
      case "conflict":
        return "Conflict";
      case "sync_error":
        return "Sync error";
      default:
        return "Local draft";
    }
  }

  function syncBadgeTone(status: string): string {
    switch (status) {
      case "pending_synced":
        return "ok";
      case "outdated":
      case "conflict":
        return "warn";
      case "sync_error":
        return "danger";
      default:
        return "accent";
    }
  }

  function commentsForLine(filePath: string, lineNumber: number, side: ReviewCommentSide): ReviewComment[] {
    return comments.filter(
      (c) => c.filePath === filePath && c.side === side && lineNumber >= c.startLine && lineNumber <= c.endLine,
    );
  }

  function threadsForLine(filePath: string, lineNumber: number, side: ReviewCommentSide): PrReviewThread[] {
    return threads.filter((t) => {
      if (t.path !== filePath) return false;
      const targetLine = t.line ?? t.original_line;
      if (targetLine !== lineNumber) return false;
      if (side === "old") return t.diff_side === "LEFT";
      return t.diff_side !== "LEFT";
    });
  }

  function fileCommentCount(filePath: string): number {
    return comments.filter((c) => c.filePath === filePath).length;
  }

  function fileThreadCount(filePath: string): number {
    return threads.filter((t) => t.path === filePath).length;
  }

  function mapStatus(raw: string): UnifiedFileStatus {
    if (raw === "added" || raw === "deleted" || raw === "renamed" || raw === "binary") return raw;
    return "modified";
  }

  const isLazyMode = $derived(Array.isArray(lazyFiles));

  const files = $derived.by<UnifiedPatchFile[]>(() => {
    if (lazyFiles) {
      return lazyFiles.map((entry) => {
        const rawPatch = loadedPatches[entry.path];
        if (rawPatch) {
          const parsed = splitUnifiedPatch(rawPatch);
          if (parsed.length > 0) {
            return {
              ...parsed[0],
              path: entry.path,
              oldPath: entry.old_path ?? parsed[0].oldPath,
              status: mapStatus(entry.status),
              additions: entry.additions,
              deletions: entry.deletions,
              binary: entry.binary || parsed[0].binary,
            };
          }
        }
        return {
          path: entry.path,
          oldPath: entry.old_path,
          status: mapStatus(entry.status),
          additions: entry.additions,
          deletions: entry.deletions,
          binary: entry.binary,
          hunks: [],
        };
      });
    }
    return splitUnifiedPatch(patch);
  });

  let fileFilter = $state("");
  const indexedFiles = $derived.by(() => {
    const query = fileFilter.trim().toLowerCase();
    return files
      .map((file, idx) => ({
        file,
        lazyEntry: lazyFiles?.[idx] ?? null,
        key: `${idx}:${file.path}`,
      }))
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
    for (const file of files) {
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
  const CONTEXT_EXPAND_STEP = 20;

  function formatByteCount(bytes: number): string {
    if (bytes < 1024) return `${bytes} B`;
    if (bytes < 1024 * 1024) return `${Math.round(bytes / 1024)} KB`;
    return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
  }

  let resetSignature = $state("");
  $effect(() => {
    const sig = isLazyMode
      ? `lazy:${(lazyFiles ?? []).map((f) => f.path).join("\n")}`
      : `patch:${patch.length}:${files.map((f) => f.path).join("\n")}`;
    if (sig === resetSignature) return;
    resetSignature = sig;
    const initial: Record<string, boolean> = {};
    const expandAll = files.length <= defaultExpandLimit;
    for (let i = 0; i < files.length; i += 1) {
      const open = expandAll || i < 2;
      initial[`${i}:${files[i].path}`] = open;
      if (open && lazyFiles?.[i] && onRequestFilePatch && !(files[i].path in loadedPatches) && !loadingFiles[files[i].path]) {
        onRequestFilePatch(lazyFiles[i]);
      }
    }
    expandedMap = initial;
    lineLimits = {};
    fileFilter = "";
    expandedContext = {};
    contextErrors = {};
  });

  function isExpanded(key: string): boolean {
    if (key in expandedMap) return expandedMap[key];
    const sep = key.indexOf(":");
    const index = sep > 0 ? Number(key.slice(0, sep)) : -1;
    return files.length <= defaultExpandLimit || (index >= 0 && index < 2);
  }

  function toggleFile(key: string, lazyEntry: PrChangedFile | null) {
    const nextOpen = !isExpanded(key);
    expandedMap = { ...expandedMap, [key]: nextOpen };
    if (
      nextOpen &&
      lazyEntry &&
      onRequestFilePatch &&
      !(lazyEntry.path in loadedPatches) &&
      !loadingFiles[lazyEntry.path]
    ) {
      onRequestFilePatch(lazyEntry);
    }
  }

  function setAllExpanded(open: boolean) {
    const next: Record<string, boolean> = {};
    for (let i = 0; i < files.length; i += 1) {
      next[`${i}:${files[i].path}`] = open;
      if (
        open &&
        lazyFiles?.[i] &&
        onRequestFilePatch &&
        !(files[i].path in loadedPatches) &&
        !loadingFiles[files[i].path]
      ) {
        onRequestFilePatch(lazyFiles[i]);
      }
    }
    expandedMap = next;
  }

  async function expandContextGap(
    gapKey: string,
    filePath: string,
    startLine: number,
    endLine: number,
  ) {
    if (!onExpandContext || expandingContext[gapKey] || endLine < startLine) return;
    expandingContext = { ...expandingContext, [gapKey]: true };
    contextErrors = { ...contextErrors, [gapKey]: "" };
    try {
      const fetched = await onExpandContext(filePath, startLine, endLine);
      const lines: UnifiedDiffLine[] = fetched.map((text, idx) => ({
        kind: "ctx",
        oldLine: startLine + idx,
        newLine: startLine + idx,
        text,
      }));
      expandedContext = { ...expandedContext, [gapKey]: lines };
    } catch (error) {
      contextErrors = {
        ...contextErrors,
        [gapKey]: error instanceof Error ? error.message : String(error),
      };
    } finally {
      expandingContext = { ...expandingContext, [gapKey]: false };
    }
  }

  async function sendReply(threadId: string) {
    const body = (threadReplies[threadId] ?? "").trim();
    if (!body || !onReplyThread) return;
    await onReplyThread(threadId, body);
    threadReplies = { ...threadReplies, [threadId]: "" };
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
          {#if totalBytes && totalBytes > 0}
            Diff preview truncated (total size {formatByteCount(totalBytes)}).
          {:else}
            Diff output exceeded the inline preview cap and was truncated.
          {/if}
        </span>
      {/if}
    </div>
  {/if}

  {#if files.length === 0}
    <div class="flex items-center gap-2 rounded border border-border px-3 py-3 text-textMuted">
      <FileDiff size={14} />
      <span>{emptyMessage}</span>
    </div>
  {:else}
    <div class="flex flex-wrap items-center justify-between gap-2 text-micro font-mono text-textMuted">
      <span>
        {files.length} {files.length === 1 ? "file" : "files"} ·
        <span class="text-ok">+{totals.additions}</span>
        <span class="mx-0.5">/</span>
        <span class="text-danger">−{totals.deletions}</span>
      </span>
      {#if files.length > 1}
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

    {#if files.length > 4}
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
      {#each indexedFiles as { file, lazyEntry, key } (key)}
        {@const open = isExpanded(key)}
        {@const isViewed = viewedFiles?.has(file.path) ?? false}
        {@const isPatchLoading = Boolean(loadingFiles[file.path])}
        {@const patchError = fileErrors[file.path]}
        {@const patchLoaded = !isLazyMode || file.path in loadedPatches}
        <div class="rounded border border-border bg-background overflow-hidden" data-testid="unified-file-card">
          <div class="flex items-center justify-between gap-2 px-2.5 py-1.5 hover:bg-background/80 transition-colors">
            <button
              type="button"
              class="flex-1 min-w-0 flex items-center gap-1.5 text-left"
              aria-expanded={open}
              onclick={() => toggleFile(key, lazyEntry)}
            >
              {#if open}
                <ChevronDown size={13} class="shrink-0 text-textMuted" />
              {:else}
                <ChevronRight size={13} class="shrink-0 text-textMuted" />
              {/if}
              <span class="truncate font-mono text-micro text-text">
                {#if file.oldPath && file.status === "renamed"}
                  {file.oldPath} → {file.path}
                {:else}
                  {file.path}
                {/if}
              </span>
            </button>
            <span class="flex items-center gap-2 shrink-0 font-mono text-micro">
              {#if fileThreadCount(file.path) > 0}
                <span class="gp-chip" data-tone="neutral" data-testid="unified-file-thread-count">
                  {fileThreadCount(file.path)} thread{fileThreadCount(file.path) === 1 ? "" : "s"}
                </span>
              {/if}
              {#if fileCommentCount(file.path) > 0}
                <span class="gp-chip" data-tone="accent" data-testid="unified-file-comment-count">
                  {fileCommentCount(file.path)} note{fileCommentCount(file.path) === 1 ? "" : "s"}
                </span>
              {/if}
              {#if file.status !== "modified"}
                <span class="gp-chip" data-tone={statusTone(file.status)}>{file.status}</span>
              {/if}
              {#if !file.binary}
                <span class="text-ok">+{file.additions}</span>
                <span class="text-danger">−{file.deletions}</span>
              {/if}
              {#if onToggleFileViewed}
                <button
                  type="button"
                  class="gp-btn"
                  data-size="sm"
                  data-variant={isViewed ? "primary" : "ghost"}
                  aria-pressed={isViewed}
                  data-testid="unified-file-viewed-btn"
                  onclick={() => onToggleFileViewed?.(file.path, !isViewed)}
                >
                  {isViewed ? "Viewed" : "Mark viewed"}
                </button>
              {/if}
            </span>
          </div>

          {#if open}
            {#if isLazyMode && isPatchLoading && !patchLoaded}
              <div class="px-3 py-2 text-micro font-mono text-textMuted">
                Loading diff for {file.path}…
              </div>
            {:else if isLazyMode && patchError}
              <div class="px-3 py-2 flex items-center justify-between gap-2 text-micro text-danger">
                <span>{patchError}</span>
                {#if lazyEntry && onRequestFilePatch}
                  <button type="button" class="gp-btn shrink-0" data-size="sm" onclick={() => onRequestFilePatch?.(lazyEntry)}>
                    Try again
                  </button>
                {/if}
              </div>
            {:else if isLazyMode && !patchLoaded}
              <div class="px-3 py-2 flex items-center justify-between gap-2 text-micro font-mono text-textMuted">
                <span>Patch loaded on demand.</span>
                {#if lazyEntry && onRequestFilePatch}
                  <button type="button" class="gp-btn shrink-0" data-size="sm" onclick={() => onRequestFilePatch?.(lazyEntry)}>
                    Load diff
                  </button>
                {/if}
              </div>
            {:else if file.binary}
              <div class="px-3 py-2 text-micro font-mono text-textMuted">
                Binary file differs.
              </div>
            {:else if file.hunks.length === 0}
              <div class="px-3 py-2 text-micro font-mono text-textMuted">
                No line hunks (mode/rename change only).
              </div>
            {:else}
              {@const totalLines = file.hunks.reduce((acc, h) => acc + h.lines.length, 0)}
              {@const requestedLimit = lineLimits[key] ?? MAX_LINES_PER_FILE}
              {@const effectiveCap = unlimitedLines ? totalLines : MAX_RENDERED_LINES_PER_FILE}
              {@const limit = Math.min(requestedLimit, effectiveCap)}
              {@const shownLines = Math.min(limit, totalLines)}
              {@const remaining = Math.max(0, totalLines - shownLines)}
              {@const canExpandMore = limit < effectiveCap}
              {@const nextStep = Math.min(LINE_CHUNK_SIZE, Math.max(0, effectiveCap - shownLines), remaining)}
              <div class="overflow-x-auto font-mono text-micro leading-[18px] pb-1">
                {#each file.hunks as hunk, hunkIdx (hunkIdx)}
                  {@const priorLines = file.hunks.slice(0, hunkIdx).reduce((acc, h) => acc + h.lines.length, 0)}
                  {#if priorLines < limit}
                    {@const prevHunk = hunkIdx > 0 ? file.hunks[hunkIdx - 1] : null}
                    {@const prevEndNew = prevHunk
                      ? prevHunk.lines.reduce((max, l) => Math.max(max, l.newLine ?? 0), prevHunk.newStart)
                      : 0}
                    {@const gapEnd = hunk.newStart - 1}
                    {@const gapStart = Math.max(prevEndNew + 1, gapEnd - CONTEXT_EXPAND_STEP + 1)}
                    {@const gapKey = `${key}:gap:${hunkIdx}`}
                    {@const extraLines = expandedContext[gapKey]}
                    {#if onExpandContext && gapEnd >= gapStart && gapEnd > 0}
                      {#if extraLines && extraLines.length > 0}
                        {#each extraLines as ctxLine, ctxIdx (ctxIdx)}
                          <div class="flex items-stretch whitespace-pre text-textMuted bg-surface/35" data-testid="unified-expanded-context-line">
                            <span class="w-10 shrink-0 px-1.5 text-right select-none opacity-60">{ctxLine.oldLine ?? ""}</span>
                            <span class="w-10 shrink-0 pr-2 pl-1.5 text-right select-none opacity-60">{ctxLine.newLine ?? ""}</span>
                            <span class="w-5 shrink-0 text-center select-none"> </span>
                            <span class="px-1.5 flex-1">{ctxLine.text}</span>
                          </div>
                        {/each}
                      {:else}
                        <div class="flex items-center justify-between gap-2 bg-surface/65 px-2.5 py-0.5 text-micro text-textMuted">
                          <button
                            type="button"
                            class="inline-flex items-center gap-1 text-accent hover:underline"
                            disabled={Boolean(expandingContext[gapKey])}
                            data-testid="unified-expand-context-btn"
                            onclick={() => void expandContextGap(gapKey, file.path, gapStart, gapEnd)}
                          >
                            <ChevronsUpDown size={11} />
                            <span>
                              {expandingContext[gapKey]
                                ? "Loading context…"
                                : `Expand context (lines ${gapStart}–${gapEnd})`}
                            </span>
                          </button>
                          {#if contextErrors[gapKey]}
                            <span class="text-danger font-sans">{contextErrors[gapKey]}</span>
                          {/if}
                        </div>
                      {/if}
                    {/if}
                    <div class="bg-accent/5 text-textMuted px-2.5 py-0.5 select-none">
                      {hunk.header}
                    </div>
                    {#each hunk.lines.slice(0, Math.max(0, limit - priorLines)) as line, lineIdx (lineIdx)}
                      {@const side = line.kind === "del" ? "old" : line.kind === "add" ? "new" : "ctx"}
                      {@const lineNum = side === "old" ? (line.oldLine ?? 0) : (line.newLine ?? line.oldLine ?? 0)}
                      {@const rowKey = `${key}:${hunkIdx}:${lineIdx}`}
                      {@const lineComments = lineNum > 0 ? commentsForLine(file.path, lineNum, side) : []}
                      {@const lineThreads = lineNum > 0 ? threadsForLine(file.path, lineNum, side) : []}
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
                      {#each lineThreads as thread (thread.id)}
                        <div
                          class="mx-4 my-1 rounded border border-border bg-surface p-2 font-sans text-micro text-textPrimary space-y-1.5"
                          data-testid="unified-inline-thread"
                        >
                          <div class="flex flex-wrap items-center justify-between gap-2">
                            <span class="inline-flex items-center gap-1.5 font-mono text-textMuted">
                              <MessageSquare size={11} />
                              <span>{thread.path}:{thread.line ?? thread.original_line ?? 1}</span>
                              {#if thread.is_resolved}
                                <span class="gp-chip" data-tone="ok">Resolved</span>
                              {/if}
                              {#if thread.is_outdated}
                                <span class="gp-chip" data-tone="warn">Outdated</span>
                              {/if}
                            </span>
                            {#if onResolveThread}
                              <button
                                type="button"
                                class="gp-btn"
                                data-size="sm"
                                data-variant="ghost"
                                data-testid="unified-thread-resolve-btn"
                                onclick={() => void onResolveThread?.(thread.id, !thread.is_resolved)}
                              >
                                <CheckCircle2 size={11} />
                                <span>{thread.is_resolved ? "Reopen" : "Resolve"}</span>
                              </button>
                            {/if}
                          </div>
                          {#each thread.comments as tc (tc.id)}
                            <div class="rounded bg-background/65 px-2 py-1 space-y-0.5">
                              <div class="flex items-center gap-2 text-textMuted">
                                <span class="font-medium text-textPrimary">{tc.author || "reviewer"}</span>
                                {#if tc.is_pending}
                                  <span class="gp-chip" data-tone="accent">Pending</span>
                                {/if}
                              </div>
                              <p class="whitespace-pre-wrap break-words">{tc.body}</p>
                            </div>
                          {/each}
                          {#if onReplyThread}
                            <div class="flex items-center gap-1.5 pt-1">
                              <input
                                type="text"
                                class="flex-1 min-w-0 rounded border border-border bg-background px-2 py-1 text-micro text-textPrimary outline-none"
                                placeholder="Reply to thread…"
                                aria-label={`Reply to thread on ${thread.path}`}
                                value={threadReplies[thread.id] ?? ""}
                                oninput={(e) =>
                                  (threadReplies = {
                                    ...threadReplies,
                                    [thread.id]: (e.currentTarget as HTMLInputElement).value,
                                  })}
                                onkeydown={(e) => {
                                  if (e.key === "Enter" && !e.shiftKey) {
                                    e.preventDefault();
                                    void sendReply(thread.id);
                                  }
                                }}
                              />
                              <button
                                type="button"
                                class="gp-btn shrink-0"
                                data-size="sm"
                                disabled={!(threadReplies[thread.id] ?? "").trim()}
                                onclick={() => void sendReply(thread.id)}
                              >
                                Reply
                              </button>
                            </div>
                          {/if}
                        </div>
                      {/each}
                      {#each lineComments as c (c.id)}
                        {@const syncInfo = draftSyncStatuses[c.id]}
                        <div class="mx-4 my-1 flex items-start justify-between gap-2 rounded border border-accent/35 bg-accent/10 px-2.5 py-1.5 font-sans text-micro text-textPrimary" data-testid="unified-inline-comment">
                          <div class="min-w-0 flex-1">
                            <div class="flex flex-wrap items-center gap-1.5">
                              <span class="font-mono text-accent">{c.filePath}:{c.startLine}{c.endLine > c.startLine ? `-${c.endLine}` : ""}</span>
                              {#if syncInfo}
                                <span
                                  class="gp-chip"
                                  data-tone={syncBadgeTone(syncInfo.status)}
                                  data-testid="unified-comment-sync-badge"
                                >
                                  {syncBadgeLabel(syncInfo.status)}
                                </span>
                              {/if}
                            </div>
                            <p class="mt-0.5 whitespace-pre-wrap break-words">{c.note}</p>
                            {#if syncInfo?.error}
                              <p class="mt-0.5 text-danger">{syncInfo.error}</p>
                            {/if}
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
                            placeholder="Write review comment…"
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
                        onclick={() => (lineLimits = { ...lineLimits, [key]: Math.min(effectiveCap, shownLines + LINE_CHUNK_SIZE) })}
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
