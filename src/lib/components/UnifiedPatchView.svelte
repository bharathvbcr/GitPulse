<script lang="ts">
  import {
    Bot,
    Check,
    ChevronDown,
    ChevronRight,
    FileDiff,
    Filter,
    MessageSquarePlus,
    Pencil,
    Reply,
    RotateCcw,
    Trash2,
  } from "@lucide/svelte";
  import { tick } from "svelte";
  import { splitUnifiedPatch, type UnifiedFileStatus } from "../diff/unifiedPatch";
  import type { AddReviewCommentInput, ReviewComment, ReviewCommentSide } from "../diff/reviewComments";
  import type { PullRequestReviewComment, PullRequestReviewThread } from "../github/types";

  interface Props {
    patch: string;
    truncated?: boolean;
    redacted?: boolean;
    totalBytes?: number;
    emptyMessage?: string;
    defaultExpandLimit?: number;
    comments?: readonly ReviewComment[];
    onAddComment?: (input: Omit<AddReviewCommentInput, "scopeKey">) => void;
    onRemoveComment?: (id: string) => void;
    /** Synced GitHub pending review comments for this PR. */
    pendingComments?: readonly PullRequestReviewComment[];
    /** Published GitHub review threads for this PR. */
    reviewThreads?: readonly PullRequestReviewThread[];
    /** Whether the viewer already has an active GitHub pending review. */
    hasPendingReview?: boolean;
    /** Whether GitHub inline reviewing is enabled (e.g. PR is open). */
    canGithubReview?: boolean;
    /** Comment or thread IDs currently syncing with GitHub. */
    syncingIds?: readonly string[];
    /** Target line to expand and scroll into view from the Review Inspector rail. */
    highlightedTarget?: { filePath: string; line: number; side?: string; token: number } | null;
    onAddGithubComment?: (input: {
      filePath: string;
      line: number;
      side: ReviewCommentSide;
      body: string;
    }) => Promise<boolean> | void;
    onEditPendingComment?: (commentId: string, body: string) => Promise<boolean> | void;
    onDeletePendingComment?: (commentId: string) => Promise<boolean> | void;
    onReplyThread?: (threadId: string, body: string) => Promise<boolean> | void;
    onToggleResolveThread?: (threadId: string, resolve: boolean) => Promise<boolean> | void;
  }

  let {
    patch,
    truncated = false,
    redacted = false,
    totalBytes,
    emptyMessage = "No textual changes in this diff.",
    defaultExpandLimit = 6,
    comments = [],
    onAddComment,
    onRemoveComment,
    pendingComments = [],
    reviewThreads = [],
    hasPendingReview = false,
    canGithubReview = false,
    syncingIds = [],
    highlightedTarget = null,
    onAddGithubComment,
    onEditPendingComment,
    onDeletePendingComment,
    onReplyThread,
    onToggleResolveThread,
  }: Props = $props();

  let rootEl = $state<HTMLDivElement | null>(null);

  let draftAnchor = $state<{
    filePath: string;
    lineNumber: number;
    side: ReviewCommentSide;
    snippet: string;
    rowKey: string;
  } | null>(null);
  let draftNote = $state("");
  let draftMode = $state<"github" | "agent">("github");
  let submittingDraft = $state(false);

  let editingCommentId = $state<string | null>(null);
  let editingBody = $state("");

  let replyingThreadId = $state<string | null>(null);
  let replyBody = $state("");

  let activeHighlightKey = $state<string | null>(null);

  const githubComposerEnabled = $derived(Boolean(onAddGithubComment && canGithubReview));
  const canOpenLineComposer = $derived(Boolean(onAddComment || githubComposerEnabled));

  function openComposer(anchor: {
    filePath: string;
    lineNumber: number;
    side: ReviewCommentSide;
    snippet: string;
    rowKey: string;
  }) {
    draftAnchor = anchor;
    draftNote = "";
    draftMode = githubComposerEnabled ? "github" : "agent";
  }

  async function submitDraftComment(targetMode: "github" | "agent" = draftMode) {
    if (!draftAnchor || !draftNote.trim() || submittingDraft) return;
    const text = draftNote.trim();
    if (targetMode === "github" && onAddGithubComment && canGithubReview) {
      submittingDraft = true;
      try {
        const ok = await onAddGithubComment({
          filePath: draftAnchor.filePath,
          line: draftAnchor.lineNumber,
          side: draftAnchor.side,
          body: text,
        });
        if (ok !== false) {
          draftAnchor = null;
          draftNote = "";
        }
      } finally {
        submittingDraft = false;
      }
      return;
    }
    if (onAddComment) {
      onAddComment({
        filePath: draftAnchor.filePath,
        startLine: draftAnchor.lineNumber,
        endLine: draftAnchor.lineNumber,
        side: draftAnchor.side,
        snippet: draftAnchor.snippet,
        note: text,
      });
      draftAnchor = null;
      draftNote = "";
    }
  }

  async function saveEditedPendingComment(commentId: string) {
    if (!onEditPendingComment || !editingBody.trim()) return;
    const ok = await onEditPendingComment(commentId, editingBody.trim());
    if (ok !== false) {
      editingCommentId = null;
      editingBody = "";
    }
  }

  async function submitThreadReply(threadId: string) {
    if (!onReplyThread || !replyBody.trim()) return;
    const ok = await onReplyThread(threadId, replyBody.trim());
    if (ok !== false) {
      replyingThreadId = null;
      replyBody = "";
    }
  }

  function isSyncing(id: string): boolean {
    return syncingIds.includes(id);
  }

  function matchesLineAndSide(
    itemSide: string,
    targetLine: number | null,
    oldLine: number | null,
    newLine: number | null,
    lineSide: ReviewCommentSide,
  ): boolean {
    if (targetLine == null) return false;
    if (lineSide === "old") {
      return itemSide === "old" && oldLine === targetLine;
    }
    if (lineSide === "new") {
      return itemSide !== "old" && newLine === targetLine;
    }
    // Context lines exist on both sides of the diff, so match old-side
    // comments against oldLine and new-side comments against newLine.
    if (itemSide === "old") {
      return oldLine != null && oldLine === targetLine;
    }
    return newLine != null && newLine === targetLine;
  }

  function commentsForLine(filePath: string, lineNumber: number, side: ReviewCommentSide): ReviewComment[] {
    return comments.filter(
      (c) => c.filePath === filePath && c.side === side && lineNumber >= c.startLine && lineNumber <= c.endLine,
    );
  }

  function pendingForLine(
    filePath: string,
    oldLine: number | null,
    newLine: number | null,
    side: ReviewCommentSide,
  ): PullRequestReviewComment[] {
    return pendingComments.filter((c) => {
      const targetLine = c.line ?? c.original_line;
      return c.path === filePath && matchesLineAndSide(c.side, targetLine, oldLine, newLine, side);
    });
  }

  function threadsForLine(
    filePath: string,
    oldLine: number | null,
    newLine: number | null,
    side: ReviewCommentSide,
  ): PullRequestReviewThread[] {
    return reviewThreads.filter((t) => {
      const targetLine = t.line ?? t.original_line;
      return t.path === filePath && matchesLineAndSide(t.side, targetLine, oldLine, newLine, side);
    });
  }

  function fileCommentCount(filePath: string): number {
    return comments.filter((c) => c.filePath === filePath).length;
  }

  function filePendingCount(filePath: string): number {
    return pendingComments.filter((c) => c.path === filePath).length;
  }

  function fileThreadCount(filePath: string): number {
    return reviewThreads.filter((t) => t.path === filePath && !t.is_resolved).length;
  }

  function formatShortTime(iso: string): string {
    if (!iso) return "";
    const parsed = Date.parse(iso);
    if (Number.isNaN(parsed)) return "";
    const mins = Math.max(0, Math.floor((Date.now() - parsed) / 60000));
    if (mins < 1) return "just now";
    if (mins < 60) return `${mins}m ago`;
    const hours = Math.floor(mins / 60);
    if (hours < 24) return `${hours}h ago`;
    return `${Math.floor(hours / 24)}d ago`;
  }

  const files = $derived(splitUnifiedPatch(patch));
  let fileFilter = $state("");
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

  const MAX_LINES_PER_FILE = 400;
  const LINE_CHUNK_SIZE = 400;
  const MAX_RENDERED_LINES_PER_FILE = 2000;

  function formatByteCount(bytes: number): string {
    if (bytes < 1024) return `${bytes} B`;
    if (bytes < 1024 * 1024) return `${Math.round(bytes / 1024)} KB`;
    return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
  }

  $effect(() => {
    const initial: Record<string, boolean> = {};
    const expandAll = files.length <= defaultExpandLimit;
    for (let i = 0; i < files.length; i += 1) {
      initial[`${i}:${files[i].path}`] = expandAll || i < 2;
    }
    expandedMap = initial;
    lineLimits = {};
    fileFilter = "";
  });

  $effect(() => {
    const target = highlightedTarget;
    if (!target) return;
    const matchIndex = files.findIndex((f) => f.path === target.filePath);
    if (matchIndex === -1) return;
    const fileKey = `${matchIndex}:${files[matchIndex].path}`;
    expandedMap = { ...expandedMap, [fileKey]: true };
    lineLimits = { ...lineLimits, [fileKey]: MAX_RENDERED_LINES_PER_FILE };
    const normalizedSide = target.side === "old" ? "old" : target.side ? "new" : null;
    const highlightId = normalizedSide
      ? `${target.filePath}:${normalizedSide}:${target.line}`
      : `${target.filePath}:${target.line}`;
    activeHighlightKey = highlightId;
    void tick().then(() => {
      const baseKey = CSS.escape(`${target.filePath}:${target.line}`);
      const sideSelector =
        normalizedSide === "old"
          ? `[data-diff-line-old="${baseKey}"]`
          : normalizedSide === "new"
            ? `[data-diff-line-new="${baseKey}"]`
            : null;
      const row =
        (sideSelector ? rootEl?.querySelector<HTMLElement>(sideSelector) : null) ??
        rootEl?.querySelector<HTMLElement>(`[data-diff-line="${baseKey}"]`);
      row?.scrollIntoView({ behavior: "smooth", block: "center" });
    });
    const timer = setTimeout(() => {
      if (activeHighlightKey === highlightId) activeHighlightKey = null;
    }, 1500);
    return () => clearTimeout(timer);
  });

  function isExpanded(key: string): boolean {
    if (key in expandedMap) return expandedMap[key];
    const sep = key.indexOf(":");
    const index = sep > 0 ? Number(key.slice(0, sep)) : -1;
    return files.length <= defaultExpandLimit || (index >= 0 && index < 2);
  }

  function toggleFile(key: string) {
    expandedMap = { ...expandedMap, [key]: !isExpanded(key) };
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
</script>

<div bind:this={rootEl} class="space-y-2 text-meta">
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
      {#each indexedFiles as { file, key } (key)}
        {@const open = isExpanded(key)}
        {@const pendingCount = filePendingCount(file.path)}
        {@const openThreadCount = fileThreadCount(file.path)}
        {@const localNoteCount = fileCommentCount(file.path)}
        <div class="rounded border border-border bg-background overflow-hidden">
          <button
            type="button"
            class="w-full flex items-center justify-between gap-2 px-2.5 py-1.5 text-left hover:bg-background/80 transition-colors"
            aria-expanded={open}
            onclick={() => toggleFile(key)}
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
              {#if pendingCount > 0}
                <span class="gp-chip" data-tone="warn" data-testid="unified-file-pending-count">
                  {pendingCount} pending
                </span>
              {/if}
              {#if openThreadCount > 0}
                <span class="gp-chip" data-tone="neutral" data-testid="unified-file-thread-count">
                  {openThreadCount} thread{openThreadCount === 1 ? "" : "s"}
                </span>
              {/if}
              {#if localNoteCount > 0}
                <span class="gp-chip" data-tone="accent" data-testid="unified-file-comment-count">
                  {localNoteCount} note{localNoteCount === 1 ? "" : "s"}
                </span>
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
            {#if file.binary}
              <div class="px-3 py-2 text-micro font-mono text-textMuted">
                Binary file differs.
              </div>
            {:else if file.hunks.length === 0}
              <div class="px-3 py-2 text-micro font-mono text-textMuted">
                No line hunks (mode/rename change only).
              </div>
            {:else}
              {@const requestedLimit = lineLimits[key] ?? MAX_LINES_PER_FILE}
              {@const limit = Math.min(requestedLimit, MAX_RENDERED_LINES_PER_FILE)}
              {@const totalLines = file.hunks.reduce((acc, h) => acc + h.lines.length, 0)}
              {@const shownLines = Math.min(limit, totalLines)}
              {@const remaining = Math.max(0, totalLines - shownLines)}
              {@const canExpandMore = limit < MAX_RENDERED_LINES_PER_FILE}
              {@const nextStep = Math.min(LINE_CHUNK_SIZE, Math.max(0, MAX_RENDERED_LINES_PER_FILE - shownLines), remaining)}
              <div class="overflow-x-auto font-mono text-micro leading-[18px] pb-1">
                {#each file.hunks as hunk, hunkIdx (hunkIdx)}
                  {@const priorLines = file.hunks.slice(0, hunkIdx).reduce((acc, h) => acc + h.lines.length, 0)}
                  {#if priorLines < limit}
                    <div class="bg-accent/5 text-textMuted px-2.5 py-0.5 select-none">
                      {hunk.header}
                    </div>
                    {#each hunk.lines.slice(0, Math.max(0, limit - priorLines)) as line, lineIdx (lineIdx)}
                      {@const side = line.kind === "del" ? "old" : line.kind === "add" ? "new" : "ctx"}
                      {@const lineNum = side === "old" ? (line.oldLine ?? 0) : (line.newLine ?? line.oldLine ?? 0)}
                      {@const rowKey = `${key}:${hunkIdx}:${lineIdx}`}
                      {@const lineKey = `${file.path}:${lineNum}`}
                      {@const oldLineKey = line.oldLine != null ? `${file.path}:${line.oldLine}` : undefined}
                      {@const newLineKey = line.newLine != null ? `${file.path}:${line.newLine}` : undefined}
                      {@const isHighlighted =
                        activeHighlightKey === lineKey ||
                        (line.oldLine != null && activeHighlightKey === `${file.path}:old:${line.oldLine}`) ||
                        (line.newLine != null && activeHighlightKey === `${file.path}:new:${line.newLine}`)}
                      {@const lineComments = lineNum > 0 ? commentsForLine(file.path, lineNum, side) : []}
                      {@const linePending =
                        line.oldLine != null || line.newLine != null
                          ? pendingForLine(file.path, line.oldLine, line.newLine, side)
                          : []}
                      {@const lineThreads =
                        line.oldLine != null || line.newLine != null
                          ? threadsForLine(file.path, line.oldLine, line.newLine, side)
                          : []}
                      <div
                        data-diff-line={lineNum > 0 ? lineKey : undefined}
                        data-diff-line-old={oldLineKey}
                        data-diff-line-new={newLineKey}
                        class="group flex items-stretch whitespace-pre transition-colors {line.kind === 'add'
                          ? 'bg-ok/10 text-text'
                          : line.kind === 'del'
                            ? 'bg-danger/10 text-text'
                            : line.kind === 'meta'
                              ? 'text-textMuted italic'
                              : 'text-textMuted'} {isHighlighted ? 'ring-1 ring-accent bg-accent/15' : ''}"
                      >
                        {#if canOpenLineComposer && lineNum > 0 && line.kind !== "meta"}
                          <button
                            type="button"
                            class="w-5 shrink-0 flex items-center justify-center opacity-0 group-hover:opacity-100 focus:opacity-100 text-accent hover:bg-accent/15"
                            aria-label={`Comment on ${file.path}:${lineNum}`}
                            title={`Add review comment at ${file.path}:${lineNum}`}
                            data-testid="unified-line-comment-btn"
                            onclick={() =>
                              openComposer({
                                filePath: file.path,
                                lineNumber: lineNum,
                                side,
                                snippet: `${line.kind === "add" ? "+" : line.kind === "del" ? "-" : " "} ${line.text}`,
                                rowKey,
                              })}
                          >
                            <MessageSquarePlus size={11} />
                          </button>
                        {/if}
                        <span class="w-10 shrink-0 px-1.5 text-right select-none opacity-60">{line.oldLine ?? ""}</span>
                        <span class="w-10 shrink-0 pr-2 pl-1.5 text-right select-none opacity-60">{line.newLine ?? ""}</span>
                        <span class="w-5 shrink-0 text-center select-none">{line.kind === "add" ? "+" : line.kind === "del" ? "-" : line.kind === "meta" ? "\\" : " "}</span>
                        <span class="px-1.5 flex-1">{line.text}</span>
                      </div>

                      <!-- 1. Synced GitHub Pending Review Comments -->
                      {#each linePending as pc (pc.id)}
                        <div
                          class="mx-4 my-1.5 rounded-lg border border-warn/35 bg-surface px-3 py-2 font-sans text-micro text-textPrimary space-y-1.5"
                          data-testid="unified-pending-comment"
                        >
                          <div class="flex flex-wrap items-center justify-between gap-2">
                            <div class="flex items-center gap-2 min-w-0">
                              <span class="gp-chip" data-tone="warn">Pending</span>
                              <span class="font-medium text-textPrimary">@{pc.author || "you"}</span>
                              <span class="text-textMuted">· synced with GitHub</span>
                            </div>
                            {#if editingCommentId !== pc.id}
                              <div class="flex items-center gap-1">
                                {#if onEditPendingComment}
                                  <button
                                    type="button"
                                    class="gp-btn"
                                    data-size="sm"
                                    disabled={isSyncing(pc.id)}
                                    data-testid="pending-comment-edit-btn"
                                    onclick={() => {
                                      editingCommentId = pc.id;
                                      editingBody = pc.body;
                                    }}
                                  >
                                    <Pencil size={11} />
                                    <span>Edit</span>
                                  </button>
                                {/if}
                                {#if onDeletePendingComment}
                                  <button
                                    type="button"
                                    class="gp-btn text-danger"
                                    data-size="sm"
                                    disabled={isSyncing(pc.id)}
                                    data-testid="pending-comment-delete-btn"
                                    onclick={() => void onDeletePendingComment?.(pc.id)}
                                  >
                                    <Trash2 size={11} />
                                    <span>Delete</span>
                                  </button>
                                {/if}
                              </div>
                            {/if}
                          </div>
                          {#if editingCommentId === pc.id}
                            <div class="space-y-1.5">
                              <textarea
                                class="gp-field-multi w-full min-h-14 text-xs"
                                aria-label="Edit pending review comment"
                                bind:value={editingBody}
                              ></textarea>
                              <div class="flex items-center justify-end gap-1.5">
                                <button
                                  type="button"
                                  class="gp-btn"
                                  data-size="sm"
                                  data-variant="ghost"
                                  onclick={() => {
                                    editingCommentId = null;
                                    editingBody = "";
                                  }}
                                >
                                  Cancel
                                </button>
                                <button
                                  type="button"
                                  class="gp-btn"
                                  data-size="sm"
                                  data-variant="primary"
                                  disabled={!editingBody.trim() || isSyncing(pc.id)}
                                  onclick={() => void saveEditedPendingComment(pc.id)}
                                >
                                  Save
                                </button>
                              </div>
                            </div>
                          {:else}
                            <p class="whitespace-pre-wrap break-words text-xs leading-relaxed text-textPrimary">{pc.body}</p>
                          {/if}
                        </div>
                      {/each}

                      <!-- 2. Published GitHub Review Threads -->
                      {#each lineThreads as thread (thread.id)}
                        {@const headComment = thread.comments[0]}
                        <div
                          class="mx-4 my-1.5 rounded-lg border border-edge bg-surface px-3 py-2 font-sans text-micro text-textPrimary space-y-2"
                          data-testid="unified-review-thread"
                        >
                          <div class="flex flex-wrap items-center justify-between gap-2">
                            <div class="flex items-center gap-2 min-w-0">
                              <span class="font-medium text-textPrimary">@{headComment?.author ?? "reviewer"}</span>
                              {#if headComment?.created_at}
                                <span class="text-textMuted">{formatShortTime(headComment.created_at)}</span>
                              {/if}
                              <span class="gp-chip" data-tone={thread.is_resolved ? "ok" : "neutral"}>
                                {thread.is_resolved ? "Resolved" : "Unresolved"}
                              </span>
                              {#if thread.is_outdated}
                                <span class="gp-chip" data-tone="warn">Outdated</span>
                              {/if}
                            </div>
                            <div class="flex items-center gap-1">
                              {#if onReplyThread}
                                <button
                                  type="button"
                                  class="gp-btn"
                                  data-size="sm"
                                  disabled={isSyncing(thread.id)}
                                  data-testid="thread-reply-btn"
                                  onclick={() => {
                                    replyingThreadId = replyingThreadId === thread.id ? null : thread.id;
                                    replyBody = "";
                                  }}
                                >
                                  <Reply size={11} />
                                  <span>Reply</span>
                                </button>
                              {/if}
                              {#if onToggleResolveThread}
                                <button
                                  type="button"
                                  class="gp-btn {thread.is_resolved ? '' : 'text-ok'}"
                                  data-size="sm"
                                  disabled={isSyncing(thread.id)}
                                  data-testid="thread-resolve-btn"
                                  onclick={() => void onToggleResolveThread?.(thread.id, !thread.is_resolved)}
                                >
                                  {#if thread.is_resolved}
                                    <RotateCcw size={11} />
                                    <span>Unresolve</span>
                                  {:else}
                                    <Check size={11} />
                                    <span>Resolve</span>
                                  {/if}
                                </button>
                              {/if}
                            </div>
                          </div>

                          <div class="space-y-1.5">
                            {#each thread.comments as tc, tcIdx (tc.id)}
                              <div class={tcIdx > 0 ? "rounded bg-background/50 px-2 py-1.5" : ""}>
                                {#if tcIdx > 0}
                                  <div class="flex items-center gap-2 text-micro text-textMuted mb-0.5">
                                    <span class="font-medium text-textPrimary">@{tc.author}</span>
                                    {#if tc.created_at}
                                      <span>{formatShortTime(tc.created_at)}</span>
                                    {/if}
                                    {#if tc.state === "PENDING"}
                                      <span class="gp-chip" data-tone="warn">Pending</span>
                                    {/if}
                                  </div>
                                {/if}
                                <p class="whitespace-pre-wrap break-words text-xs leading-relaxed text-textPrimary">{tc.body}</p>
                              </div>
                            {/each}
                          </div>

                          {#if replyingThreadId === thread.id}
                            <div class="pt-1.5 space-y-1.5">
                              <textarea
                                class="gp-field-multi w-full min-h-12 text-xs"
                                placeholder="Write a reply on GitHub…"
                                aria-label="Reply to review thread"
                                bind:value={replyBody}
                              ></textarea>
                              <div class="flex items-center justify-end gap-1.5">
                                <button
                                  type="button"
                                  class="gp-btn"
                                  data-size="sm"
                                  data-variant="ghost"
                                  onclick={() => {
                                    replyingThreadId = null;
                                    replyBody = "";
                                  }}
                                >
                                  Cancel
                                </button>
                                <button
                                  type="button"
                                  class="gp-btn"
                                  data-size="sm"
                                  data-variant="primary"
                                  disabled={!replyBody.trim() || isSyncing(thread.id)}
                                  onclick={() => void submitThreadReply(thread.id)}
                                >
                                  Reply
                                </button>
                              </div>
                            </div>
                          {/if}
                        </div>
                      {/each}

                      <!-- 3. Local Agent / Mavi Notes (isolated from GitHub) -->
                      {#each lineComments as c (c.id)}
                        <div class="mx-4 my-1 flex items-start justify-between gap-2 rounded border border-accent/35 bg-accent/10 px-2.5 py-1.5 font-sans text-micro text-textPrimary" data-testid="unified-inline-comment">
                          <div class="min-w-0 flex-1">
                            <div class="flex flex-wrap items-center gap-1.5">
                              {#if githubComposerEnabled}
                                <span class="gp-chip" data-tone="accent">
                                  <Bot size={10} />
                                  <span>Local agent note</span>
                                </span>
                              {/if}
                              <span class="font-mono text-accent">{c.filePath}:{c.startLine}{c.endLine > c.startLine ? `-${c.endLine}` : ""}</span>
                            </div>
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

                      <!-- Inline Line Composer -->
                      {#if draftAnchor?.rowKey === rowKey}
                        <div class="mx-4 my-1.5 rounded-lg border border-accent/35 bg-surface p-2.5 font-sans space-y-2" data-testid="unified-comment-composer">
                          <div class="flex flex-wrap items-center justify-between gap-2">
                            <span class="text-micro font-mono text-textMuted">
                              Comment on {draftAnchor.filePath}:{draftAnchor.lineNumber}
                            </span>
                            {#if githubComposerEnabled && onAddComment}
                              <div class="gp-segmented inline-flex p-0.5!" role="radiogroup" aria-label="Comment destination">
                                <button
                                  type="button"
                                  class="gp-seg-btn px-2! text-micro"
                                  data-active={draftMode === "github" ? "true" : "false"}
                                  onclick={() => (draftMode = "github")}
                                >
                                  GitHub review
                                </button>
                                <button
                                  type="button"
                                  class="gp-seg-btn px-2! text-micro"
                                  data-active={draftMode === "agent" ? "true" : "false"}
                                  onclick={() => (draftMode = "agent")}
                                >
                                  Local agent note
                                </button>
                              </div>
                            {/if}
                          </div>
                          <textarea
                            class="gp-field-multi w-full min-h-14 text-xs"
                            placeholder={draftMode === "github" && githubComposerEnabled
                              ? "Write a line comment for your GitHub pending review…"
                              : "Write a private review note for the agent or Mavi…"}
                            aria-label={`Review note for ${draftAnchor.filePath}:${draftAnchor.lineNumber}`}
                            bind:value={draftNote}
                            disabled={submittingDraft}
                            onkeydown={(e) => {
                              if ((e.metaKey || e.ctrlKey) && e.key === "Enter") {
                                e.preventDefault();
                                void submitDraftComment();
                              } else if (e.key === "Escape") {
                                e.preventDefault();
                                draftAnchor = null;
                              }
                            }}
                          ></textarea>
                          <div class="flex flex-wrap items-center justify-between gap-2">
                            {#if githubComposerEnabled}
                              <span class="text-micro text-textMuted">
                                {draftMode === "github"
                                  ? "Saved as a Pending draft comment on GitHub."
                                  : "Kept locally in memory — never sent to GitHub."}
                              </span>
                            {:else}
                              <span></span>
                            {/if}
                            <div class="flex items-center gap-1.5">
                              <button
                                type="button"
                                class="gp-btn"
                                data-size="sm"
                                data-variant="ghost"
                                disabled={submittingDraft}
                                onclick={() => (draftAnchor = null)}
                              >
                                Cancel
                              </button>
                              {#if githubComposerEnabled && draftMode === "github"}
                                <button
                                  type="button"
                                  class="gp-btn"
                                  data-size="sm"
                                  data-variant="primary"
                                  disabled={!draftNote.trim() || submittingDraft}
                                  data-testid="composer-submit-github"
                                  onclick={() => void submitDraftComment("github")}
                                >
                                  {hasPendingReview ? "Add to GitHub review" : "Start pending review"}
                                </button>
                              {:else}
                                <button
                                  type="button"
                                  class="gp-btn"
                                  data-size="sm"
                                  data-variant="primary"
                                  disabled={!draftNote.trim() || submittingDraft}
                                  data-testid="composer-submit-agent"
                                  onclick={() => void submitDraftComment("agent")}
                                >
                                  {githubComposerEnabled ? "Queue for agent" : "Add comment"}
                                </button>
                              {/if}
                            </div>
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
