<script lang="ts">
  import { ChevronDown, ChevronRight, FileDiff, Filter, MessageSquarePlus, Trash2 } from "@lucide/svelte";
  import {
    expandUnifiedPatchFile,
    splitUnifiedPatch,
    UNIFIED_CONTEXT_EXPAND_STEP,
    type UnifiedFileStatus,
    type UnifiedPatchFile,
  } from "../diff/unifiedPatch";
  import {
    buildCommentIndexes,
    flattenPatchDisplayRows,
    LINE_CHUNK_SIZE,
    SOFT_LINE_LIMIT,
    type DraftCommentAnchor,
    type PatchDisplayRow,
  } from "../diff/unifiedPatchRows";
  import type { AddReviewCommentInput, ReviewComment } from "../diff/reviewComments";
  import type { UnifiedDiffLine } from "../diff/unifiedPatch";
  import type { PullRequestReviewThread } from "../github/types";
  import { formatRelativeTime } from "../format";
  import VirtualList from "./VirtualList.svelte";

  interface Props {
    patch?: string;
    files?: readonly UnifiedPatchFile[];
    truncated?: boolean;
    redacted?: boolean;
    totalBytes?: number;
    emptyMessage?: string;
    defaultExpandLimit?: number;
    comments?: readonly ReviewComment[];
    reviewThreads?: readonly PullRequestReviewThread[];
    threadBusyId?: string | null;
    onAddComment?: (input: Omit<AddReviewCommentInput, "scopeKey">) => void;
    onRemoveComment?: (id: string) => void;
    onReplyThread?: (threadId: string, body: string) => Promise<void> | void;
    onToggleThreadResolved?: (threadId: string, resolved: boolean) => Promise<void> | void;
    onLoadFilePatch?: (filePath: string) => void | Promise<void>;
    loadingFilePaths?: ReadonlySet<string>;
    filePatchErrors?: Readonly<Record<string, string>>;
    filePatchNotices?: Readonly<Record<string, string>>;
    totalFileCount?: number;
    hasMoreFiles?: boolean;
    loadingMoreFiles?: boolean;
    onLoadMoreFiles?: () => void;
    maxFilesNotice?: string | null;
    loadFileLines?: (filePath: string) => Promise<readonly string[] | null>;
  }

  let {
    patch = "",
    files: structuredFiles,
    truncated = false,
    redacted = false,
    totalBytes,
    emptyMessage = "No textual changes in this diff.",
    defaultExpandLimit = 6,
    comments = [],
    reviewThreads = [],
    threadBusyId = null,
    onAddComment,
    onRemoveComment,
    onReplyThread,
    onToggleThreadResolved,
    onLoadFilePatch,
    loadingFilePaths,
    filePatchErrors,
    filePatchNotices,
    totalFileCount,
    hasMoreFiles = false,
    loadingMoreFiles = false,
    onLoadMoreFiles,
    maxFilesNotice = null,
    loadFileLines,
  }: Props = $props();

  let draftAnchor = $state<DraftCommentAnchor | null>(null);
  let draftNote = $state("");
  let outdatedOpen = $state(false);
  let replyingThreadId = $state<string | null>(null);
  let replyDraft = $state("");

  function formatIsoRelative(iso: string): string {
    const ms = Date.parse(iso);
    if (!Number.isFinite(ms)) return "";
    return formatRelativeTime(Math.floor(ms / 1000));
  }

  async function submitThreadReply(threadId: string) {
    const body = replyDraft.trim();
    if (!body || !onReplyThread) return;
    await onReplyThread(threadId, body);
    replyingThreadId = null;
    replyDraft = "";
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

  const commentIndexes = $derived(buildCommentIndexes(comments));
  const files = $derived(structuredFiles ?? splitUnifiedPatch(patch));
  let fileFilter = $state("");

  const anchoredLineIndex = $derived.by(() => {
    const present = new Set<string>();
    if (reviewThreads.length === 0) return present;
    for (const file of files) {
      for (const hunk of file.hunks) {
        for (const line of hunk.lines) {
          if (line.kind === "del" && line.oldLine) {
            present.add(`${file.path}:LEFT:${line.oldLine}`);
          } else if (line.kind === "add" && line.newLine) {
            present.add(`${file.path}:RIGHT:${line.newLine}`);
          } else if (line.kind === "ctx") {
            if (line.newLine) present.add(`${file.path}:RIGHT:${line.newLine}`);
            if (line.oldLine) present.add(`${file.path}:LEFT:${line.oldLine}`);
          }
        }
      }
    }
    return present;
  });

  const partitionedThreads = $derived.by(() => {
    const byLine = new Map<string, PullRequestReviewThread[]>();
    const byFile = new Map<string, number>();
    const outdated: PullRequestReviewThread[] = [];
    for (const thread of reviewThreads) {
      const key =
        !thread.is_outdated && thread.line !== null
          ? `${thread.path}:${thread.side}:${thread.line}`
          : null;
      if (key && anchoredLineIndex.has(key)) {
        const list = byLine.get(key) ?? [];
        list.push(thread);
        byLine.set(key, list);
        byFile.set(thread.path, (byFile.get(thread.path) ?? 0) + 1);
      } else {
        outdated.push(thread);
      }
    }
    return { byLine, byFile, outdated };
  });

  function threadsForDiffLine(filePath: string, line: UnifiedDiffLine): readonly PullRequestReviewThread[] {
    const { kind, oldLine, newLine } = line;
    if (kind === "del") {
      return oldLine ? (partitionedThreads.byLine.get(`${filePath}:LEFT:${oldLine}`) ?? []) : [];
    }
    if (kind === "add") {
      return newLine ? (partitionedThreads.byLine.get(`${filePath}:RIGHT:${newLine}`) ?? []) : [];
    }
    if (kind === "ctx") {
      const right = newLine ? (partitionedThreads.byLine.get(`${filePath}:RIGHT:${newLine}`) ?? []) : [];
      const left = oldLine ? (partitionedThreads.byLine.get(`${filePath}:LEFT:${oldLine}`) ?? []) : [];
      return left.length === 0 ? right : [...right, ...left];
    }
    return [];
  }

  function threadCountForFile(filePath: string): number {
    return partitionedThreads.byFile.get(filePath) ?? 0;
  }

  const indexedFiles = $derived.by(() => {
    const query = fileFilter.trim().toLowerCase();
    return files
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
    for (const file of files) {
      additions += file.additions;
      deletions += file.deletions;
    }
    return { additions, deletions };
  });

  let expandedMap = $state<Record<string, boolean>>({});
  let lineLimits = $state<Record<string, number>>({});

  function formatByteCount(bytes: number): string {
    if (bytes < 1024) return `${bytes} B`;
    if (bytes < 1024 * 1024) return `${Math.round(bytes / 1024)} KB`;
    return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
  }

  // Reset expansion state when a raw patch string changes; preserve user
  // expansion state when structured paginated files append pages or fill in patches.
  $effect(() => {
    if (structuredFiles === undefined) {
      void patch;
      const initial: Record<string, boolean> = {};
      const expandAll = files.length <= defaultExpandLimit;
      for (let i = 0; i < files.length; i += 1) {
        initial[`${i}:${files[i].path}`] = expandAll || i < 2;
      }
      expandedMap = initial;
      lineLimits = {};
      fileFilter = "";
      resetContextExpansion();
      draftAnchor = null;
    } else if (structuredFiles.length === 0) {
      expandedMap = {};
      lineLimits = {};
      fileFilter = "";
      resetContextExpansion();
    }
  });

  let fileLinesCache = $state<Map<string, readonly string[]>>(new Map());
  let expandedAboveByFile = $state<Map<string, Map<number, number>>>(new Map());
  let expandedBelowByFile = $state<Map<string, Map<number, number>>>(new Map());
  let expandingKey = $state<string | null>(null);
  /** Bumped whenever the diff resets, so an in-flight context load is discarded. */
  let expandGeneration = 0;

  const EMPTY_EXPAND_MAP: ReadonlyMap<number, number> = new Map();
  const canExpandContext = $derived(Boolean(loadFileLines && !truncated));

  function resetContextExpansion() {
    fileLinesCache = new Map();
    expandedAboveByFile = new Map();
    expandedBelowByFile = new Map();
    expandingKey = null;
    expandGeneration += 1;
  }

  async function expandHunk(
    fileKey: string,
    filePath: string,
    hunkIdx: number,
    direction: "above" | "below",
  ): Promise<void> {
    if (!canExpandContext || !loadFileLines || !filePath) return;
    const opKey = `${fileKey}:${hunkIdx}`;
    if (expandingKey === opKey) return;
    const generation = expandGeneration;
    expandingKey = opKey;
    try {
      if (!fileLinesCache.has(filePath)) {
        const loaded = await loadFileLines(filePath);
        if (generation !== expandGeneration || !loaded) return;
        const nextCache = new Map(fileLinesCache);
        nextCache.set(filePath, loaded);
        fileLinesCache = nextCache;
      }
      if (generation !== expandGeneration) return;
      if (direction === "above") {
        const nextOuter = new Map(expandedAboveByFile);
        const nextInner = new Map(nextOuter.get(fileKey) ?? []);
        nextInner.set(hunkIdx, (nextInner.get(hunkIdx) ?? 0) + UNIFIED_CONTEXT_EXPAND_STEP);
        nextOuter.set(fileKey, nextInner);
        expandedAboveByFile = nextOuter;
      } else {
        const nextOuter = new Map(expandedBelowByFile);
        const nextInner = new Map(nextOuter.get(fileKey) ?? []);
        nextInner.set(hunkIdx, (nextInner.get(hunkIdx) ?? 0) + UNIFIED_CONTEXT_EXPAND_STEP);
        nextOuter.set(fileKey, nextInner);
        expandedBelowByFile = nextOuter;
      }
      draftAnchor = null;
    } finally {
      if (expandingKey === opKey) expandingKey = null;
    }
  }

  function isExpanded(key: string): boolean {
    if (key in expandedMap) return expandedMap[key];
    const sep = key.indexOf(":");
    const index = sep > 0 ? Number(key.slice(0, sep)) : -1;
    return files.length <= defaultExpandLimit || (index >= 0 && index < 2);
  }

  function toggleFile(key: string, file: UnifiedPatchFile) {
    const nextOpen = !isExpanded(key);
    expandedMap = { ...expandedMap, [key]: nextOpen };
    if (
      nextOpen &&
      file.patchLoaded === false &&
      onLoadFilePatch &&
      !loadingFilePaths?.has(file.path)
    ) {
      void onLoadFilePatch(file.path);
    }
  }

  function setAllExpanded(open: boolean) {
    const next: Record<string, boolean> = {};
    for (let i = 0; i < files.length; i += 1) {
      next[`${i}:${files[i].path}`] = open;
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

  /** Visible files with any requested hunk context spliced in. */
  const contextFiles = $derived.by(() => {
    if (!canExpandContext) return indexedFiles;
    return indexedFiles.map(({ file, key }) => ({
      key,
      file: expandUnifiedPatchFile(
        file,
        fileLinesCache.get(file.path),
        expandedAboveByFile.get(key) ?? EMPTY_EXPAND_MAP,
        expandedBelowByFile.get(key) ?? EMPTY_EXPAND_MAP,
      ),
    }));
  });

  const displayRows = $derived(
    flattenPatchDisplayRows({
      indexedFiles: contextFiles,
      isExpanded,
      lineLimits,
      commentIndexes,
      draftAnchor,
      loadingFilePaths,
      filePatchErrors,
      filePatchNotices,
      hasOnLoadFilePatch: Boolean(onLoadFilePatch),
      softLineLimit: SOFT_LINE_LIMIT,
      lineChunkSize: LINE_CHUNK_SIZE,
      threadsForLine: threadsForDiffLine,
      threadCountForFile,
      contextExpansion: canExpandContext,
    }),
  );

  function rowKeyFn(item: PatchDisplayRow): string {
    return item.key;
  }
</script>

<div class="space-y-2 text-meta">
  {#if redacted || truncated || maxFilesNotice}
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
      {#if maxFilesNotice}
        <span data-testid="unified-max-files-notice">{maxFilesNotice}</span>
      {/if}
    </div>
  {/if}

  {#if partitionedThreads.outdated.length > 0}
    <div class="rounded-lg border border-border bg-surface/60 overflow-hidden" data-testid="unified-outdated-threads">
      <button
        type="button"
        class="w-full flex items-center gap-1.5 px-2.5 py-1.5 text-left text-micro font-medium text-textMuted hover:text-textPrimary transition-colors"
        aria-expanded={outdatedOpen}
        data-testid="unified-outdated-threads-toggle"
        onclick={() => (outdatedOpen = !outdatedOpen)}
      >
        {#if outdatedOpen}
          <ChevronDown size={13} class="shrink-0" />
        {:else}
          <ChevronRight size={13} class="shrink-0" />
        {/if}
        <span>Outdated threads ({partitionedThreads.outdated.length})</span>
      </button>
      {#if outdatedOpen}
        <div class="px-2 pb-2 space-y-2">
          {#each partitionedThreads.outdated as thread (thread.id)}
            {@const firstComment = thread.comments[0]}
            {@const busyThread = threadBusyId === thread.id}
            <div class="rounded-lg border border-border bg-surface p-2.5 font-sans text-micro text-textPrimary space-y-2" data-testid="unified-github-thread-outdated">
              <div class="flex flex-wrap items-center justify-between gap-2">
                <div class="flex flex-wrap items-center gap-1.5 min-w-0">
                  <span class="font-mono text-textMuted truncate">
                    {thread.path}{thread.original_line ? `:${thread.original_line}` : ""}
                  </span>
                  {#if firstComment}
                    <span class="font-medium text-textPrimary">@{firstComment.author}</span>
                    {#if formatIsoRelative(firstComment.created_at)}
                      <span class="text-textMuted">· {formatIsoRelative(firstComment.created_at)}</span>
                    {/if}
                  {/if}
                  <span class="gp-chip" data-tone={thread.is_resolved ? "ok" : "neutral"}>
                    {thread.is_resolved ? "Resolved" : "Unresolved"}
                  </span>
                </div>
                <div class="flex items-center gap-1 shrink-0">
                  {#if onReplyThread}
                    <button
                      type="button"
                      class="gp-btn"
                      data-size="sm"
                      disabled={busyThread}
                      onclick={() => {
                        replyingThreadId = replyingThreadId === thread.id ? null : thread.id;
                        replyDraft = "";
                      }}
                    >Reply</button>
                  {/if}
                  {#if onToggleThreadResolved}
                    <button
                      type="button"
                      class="gp-btn"
                      data-size="sm"
                      disabled={busyThread}
                      onclick={() => void onToggleThreadResolved?.(thread.id, !thread.is_resolved)}
                    >{thread.is_resolved ? "Unresolve" : "Resolve"}</button>
                  {/if}
                </div>
              </div>
              <div class="space-y-2">
                {#each thread.comments as comment, cIdx (comment.id)}
                  <div class={cIdx > 0 ? "rounded bg-background/60 p-2" : ""}>
                    {#if cIdx > 0}
                      <div class="text-textMuted mb-0.5">
                        <span class="font-medium text-textPrimary">@{comment.author}</span>
                        {#if formatIsoRelative(comment.created_at)} · {formatIsoRelative(comment.created_at)}{/if}
                      </div>
                    {/if}
                    <p class="whitespace-pre-wrap break-words text-textPrimary/90">{comment.body}</p>
                  </div>
                {/each}
              </div>
              {#if replyingThreadId === thread.id}
                <div class="space-y-1.5 pt-1">
                  <textarea
                    class="gp-field-multi w-full min-h-12 text-xs"
                    placeholder="Write a reply…"
                    aria-label="Reply to review thread"
                    bind:value={replyDraft}
                    disabled={busyThread}
                    onkeydown={(e) => {
                      if ((e.metaKey || e.ctrlKey) && e.key === "Enter") {
                        e.preventDefault();
                        void submitThreadReply(thread.id);
                      } else if (e.key === "Escape") {
                        e.preventDefault();
                        replyingThreadId = null;
                      }
                    }}
                  ></textarea>
                  <div class="flex items-center justify-end gap-1.5">
                    <button type="button" class="gp-btn" data-size="sm" data-variant="ghost" disabled={busyThread} onclick={() => (replyingThreadId = null)}>Cancel</button>
                    <button type="button" class="gp-btn" data-size="sm" data-variant="primary" disabled={busyThread || !replyDraft.trim()} onclick={() => void submitThreadReply(thread.id)}>Reply</button>
                  </div>
                </div>
              {/if}
            </div>
          {/each}
        </div>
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
        {#if totalFileCount && totalFileCount > files.length}
          Showing {files.length} of {totalFileCount} files ·
        {:else}
          {files.length} {files.length === 1 ? "file" : "files"} ·
        {/if}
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

    <VirtualList
      items={displayRows}
      rowHeight={22}
      virtualize={true}
      variableHeight={true}
      overscan={12}
      key={rowKeyFn}
      class="max-h-[65vh] rounded border border-border bg-background"
    >
      {#snippet row(item)}
        {#if item}
          {#if item.kind === "file-header"}
            <button
              type="button"
              class="w-full flex items-center justify-between gap-2 px-2.5 py-1.5 text-left bg-surface/40 hover:bg-background/80 transition-colors"
              aria-expanded={item.expanded}
              data-testid="unified-file-header"
              onclick={() => toggleFile(item.fileKey, item.file)}
            >
              <span class="flex items-center gap-1.5 min-w-0 font-mono text-micro text-text">
                {#if item.expanded}
                  <ChevronDown size={13} class="shrink-0 text-textMuted" />
                {:else}
                  <ChevronRight size={13} class="shrink-0 text-textMuted" />
                {/if}
                <span class="truncate">
                  {#if item.file.oldPath && item.file.status === "renamed"}
                    {item.file.oldPath} → {item.file.path}
                  {:else}
                    {item.file.path}
                  {/if}
                </span>
              </span>
              <span class="flex items-center gap-2 shrink-0 font-mono text-micro">
                {#if item.commentCount > 0}
                  <span class="gp-chip" data-tone="accent" data-testid="unified-file-comment-count">
                    {item.commentCount} note{item.commentCount === 1 ? "" : "s"}
                  </span>
                {/if}
                {#if item.file.status !== "modified"}
                  <span class="gp-chip" data-tone={statusTone(item.file.status)}>{item.file.status}</span>
                {/if}
                {#if !item.file.binary}
                  <span class="text-ok">+{item.file.additions}</span>
                  <span class="text-danger">−{item.file.deletions}</span>
                {/if}
              </span>
            </button>
          {:else if item.kind === "file-message"}
            <div
              class="px-3 py-2 flex items-center justify-between gap-2 text-micro font-mono {item.tone === 'danger'
                ? 'text-danger bg-danger/10'
                : item.tone === 'warn'
                  ? 'text-warn bg-warn/10'
                  : 'text-textMuted'}"
              data-testid="unified-file-message"
            >
              <span class="min-w-0 flex-1">{item.message}</span>
              {#if item.actionLabel && onLoadFilePatch}
                <button
                  type="button"
                  class="gp-btn shrink-0"
                  data-size="sm"
                  data-testid="unified-load-file-patch"
                  onclick={() => void onLoadFilePatch?.(item.filePath)}
                >
                  {item.actionLabel}
                </button>
              {/if}
            </div>
          {:else if item.kind === "hunk-header"}
            <div class="flex items-center gap-2 bg-accent/5 text-textMuted px-2.5 py-0.5 font-mono text-micro leading-[18px] select-none">
              <span class="truncate">{item.header}</span>
              {#if item.expandable}
                {#if item.canExpandAbove > 0}
                  <button
                    type="button"
                    class="gp-btn shrink-0 px-1.5! font-sans text-micro"
                    data-size="sm"
                    data-variant="ghost"
                    data-testid="unified-expand-above"
                    disabled={expandingKey === `${item.fileKey}:${item.hunkIdx}`}
                    aria-label="Expand context above hunk"
                    title={`Expand ${Math.min(UNIFIED_CONTEXT_EXPAND_STEP, item.canExpandAbove)} context lines above`}
                    onclick={() => void expandHunk(item.fileKey, item.filePath, item.hunkIdx, "above")}
                  >
                    ↑ +{Math.min(UNIFIED_CONTEXT_EXPAND_STEP, item.canExpandAbove)}
                  </button>
                {/if}
                {#if item.canExpandBelow}
                  <button
                    type="button"
                    class="gp-btn shrink-0 px-1.5! font-sans text-micro"
                    data-size="sm"
                    data-variant="ghost"
                    data-testid="unified-expand-below"
                    disabled={expandingKey === `${item.fileKey}:${item.hunkIdx}`}
                    aria-label="Expand context below hunk"
                    title="Expand context lines below"
                    onclick={() => void expandHunk(item.fileKey, item.filePath, item.hunkIdx, "below")}
                  >
                    ↓ +{item.canExpandBelowCount !== null ? Math.min(UNIFIED_CONTEXT_EXPAND_STEP, item.canExpandBelowCount) : UNIFIED_CONTEXT_EXPAND_STEP}
                  </button>
                {/if}
              {/if}
            </div>
          {:else if item.kind === "diff-line"}
            {@const line = item.line}
            {@const rowKey = `${item.fileKey}:${item.hunkIdx}:${item.lineIdx}`}
            <div
              class="group flex items-stretch whitespace-pre overflow-x-auto font-mono text-micro leading-[18px] {line.kind === 'add'
                ? 'bg-ok/10 text-text'
                : line.kind === 'del'
                  ? 'bg-danger/10 text-text'
                  : line.kind === 'meta'
                    ? 'text-textMuted italic'
                    : 'text-textMuted'}"
              data-testid="unified-diff-line"
            >
              {#if onAddComment && item.lineNum > 0 && line.kind !== "meta"}
                <button
                  type="button"
                  class="w-5 shrink-0 flex items-center justify-center opacity-0 group-hover:opacity-100 focus:opacity-100 text-accent hover:bg-accent/15"
                  aria-label={`Comment on ${item.filePath}:${item.lineNum}`}
                  title={`Add review comment at ${item.filePath}:${item.lineNum}`}
                  data-testid="unified-line-comment-btn"
                  onclick={() => {
                    draftAnchor = {
                      filePath: item.filePath,
                      lineNumber: item.lineNum,
                      side: item.side,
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
          {:else if item.kind === "inline-comment"}
            {@const c = item.comment}
            <div class="mx-4 my-1.5 max-w-3xl flex items-start justify-between gap-2 rounded-lg border border-accent/35 bg-accent/10 px-2.5 py-2 font-sans text-micro text-textPrimary" data-testid="unified-inline-comment">
              <div class="min-w-0 flex-1">
                <span class="font-mono text-accent">Draft · {c.filePath}:{c.startLine}{c.endLine > c.startLine ? `-${c.endLine}` : ""}</span>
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
          {:else if item.kind === "review-thread"}
            {@const thread = item.thread}
            {@const firstComment = thread.comments[0]}
            {@const busyThread = threadBusyId === thread.id}
            <div class="mx-4 my-1.5 max-w-3xl rounded-lg border border-border bg-surface p-2.5 font-sans text-micro text-textPrimary space-y-2" data-testid="unified-github-thread">
              <div class="flex flex-wrap items-center justify-between gap-2">
                <div class="flex items-center gap-1.5 min-w-0">
                  {#if firstComment?.avatar_url}
                    <img src={firstComment.avatar_url} alt="@{firstComment.author}" class="w-4 h-4 rounded-full object-cover border border-border shrink-0" />
                  {/if}
                  {#if firstComment}
                    <span class="font-medium text-textPrimary">@{firstComment.author}</span>
                    {#if formatIsoRelative(firstComment.created_at)}
                      <span class="text-textMuted">· {formatIsoRelative(firstComment.created_at)}</span>
                    {/if}
                  {/if}
                  <span class="gp-chip" data-tone={thread.is_resolved ? "ok" : "neutral"} data-testid="unified-github-thread-status">
                    {thread.is_resolved ? "Resolved" : "Unresolved"}
                  </span>
                </div>
                <div class="flex items-center gap-1 shrink-0">
                  {#if onReplyThread}
                    <button
                      type="button"
                      class="gp-btn"
                      data-size="sm"
                      disabled={busyThread}
                      data-testid="unified-github-thread-reply-btn"
                      onclick={() => {
                        replyingThreadId = replyingThreadId === thread.id ? null : thread.id;
                        replyDraft = "";
                      }}
                    >Reply</button>
                  {/if}
                  {#if onToggleThreadResolved}
                    <button
                      type="button"
                      class="gp-btn"
                      data-size="sm"
                      disabled={busyThread}
                      data-testid="unified-github-thread-resolve-btn"
                      onclick={() => void onToggleThreadResolved?.(thread.id, !thread.is_resolved)}
                    >{thread.is_resolved ? "Unresolve" : "Resolve"}</button>
                  {/if}
                </div>
              </div>
              <div class="space-y-2">
                {#each thread.comments as comment, cIdx (comment.id)}
                  <div class={cIdx > 0 ? "rounded bg-background/60 p-2" : ""}>
                    {#if cIdx > 0}
                      <div class="text-textMuted mb-0.5">
                        <span class="font-medium text-textPrimary">@{comment.author}</span>
                        {#if formatIsoRelative(comment.created_at)} · {formatIsoRelative(comment.created_at)}{/if}
                      </div>
                    {/if}
                    <p class="whitespace-pre-wrap break-words text-textPrimary/90">{comment.body}</p>
                  </div>
                {/each}
              </div>
              {#if replyingThreadId === thread.id}
                <div class="space-y-1.5 pt-1" data-testid="unified-github-thread-reply-composer">
                  <textarea
                    class="gp-field-multi w-full min-h-12 text-xs"
                    placeholder="Write a reply…"
                    aria-label="Reply to review thread"
                    bind:value={replyDraft}
                    disabled={busyThread}
                    onkeydown={(e) => {
                      if ((e.metaKey || e.ctrlKey) && e.key === "Enter") {
                        e.preventDefault();
                        void submitThreadReply(thread.id);
                      } else if (e.key === "Escape") {
                        e.preventDefault();
                        replyingThreadId = null;
                      }
                    }}
                  ></textarea>
                  <div class="flex items-center justify-end gap-1.5">
                    <button type="button" class="gp-btn" data-size="sm" data-variant="ghost" disabled={busyThread} onclick={() => (replyingThreadId = null)}>Cancel</button>
                    <button type="button" class="gp-btn" data-size="sm" data-variant="primary" disabled={busyThread || !replyDraft.trim()} onclick={() => void submitThreadReply(thread.id)}>Reply</button>
                  </div>
                </div>
              {/if}
            </div>
          {:else if item.kind === "comment-composer"}
            <div class="mx-4 my-1 rounded border border-accent/35 bg-surface p-2 font-sans space-y-1.5" data-testid="unified-comment-composer">
              <div class="text-micro font-mono text-textMuted">
                Comment on {item.anchor.filePath}:{item.anchor.lineNumber}
              </div>
              <textarea
                class="gp-field-multi w-full min-h-12 text-xs"
                placeholder="Write review note for the agent…"
                aria-label={`Review note for ${item.anchor.filePath}:${item.anchor.lineNumber}`}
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
          {:else if item.kind === "file-expand-lines"}
            <div class="px-2.5 py-1.5 flex flex-wrap items-center justify-between gap-2 text-micro text-textMuted bg-surface/30" data-testid="unified-expand-lines">
              <span>Showing first {item.shownLines} of {item.totalLines} lines in {item.filePath}</span>
              <span class="flex items-center gap-1.5 shrink-0">
                <button
                  type="button"
                  class="gp-btn shrink-0"
                  data-size="sm"
                  onclick={() => (lineLimits = { ...lineLimits, [item.fileKey]: item.shownLines + item.nextStep })}
                >
                  Show {item.nextStep} more
                </button>
                {#if item.remaining > item.nextStep}
                  <button
                    type="button"
                    class="gp-btn shrink-0"
                    data-size="sm"
                    data-testid="unified-show-all-lines"
                    onclick={() => (lineLimits = { ...lineLimits, [item.fileKey]: item.totalLines })}
                  >
                    Show all ({item.remaining} more)
                  </button>
                {/if}
              </span>
            </div>
          {/if}
        {/if}
      {/snippet}
    </VirtualList>

    {#if hasMoreFiles && onLoadMoreFiles}
      <div class="flex items-center justify-between gap-2 rounded border border-border/65 bg-surface/50 px-2.5 py-1.5 text-micro text-textMuted" data-testid="unified-load-more-files-bar">
        <span>
          Loaded {files.length}{totalFileCount ? ` of ${totalFileCount}` : ""} changed files
        </span>
        <button
          type="button"
          class="gp-btn shrink-0"
          data-size="sm"
          disabled={loadingMoreFiles}
          data-testid="unified-load-more-files"
          onclick={onLoadMoreFiles}
        >
          {loadingMoreFiles ? "Loading…" : "Load more files"}
        </button>
      </div>
    {/if}
  {/if}
</div>
