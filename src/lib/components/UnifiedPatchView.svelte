<script lang="ts">
  import {
    CheckCircle2,
    ChevronDown,
    ChevronRight,
    FileDiff,
    Filter,
    MessageSquarePlus,
    Reply,
    RotateCcw,
    Trash2,
  } from "@lucide/svelte";
  import { splitUnifiedPatch, type UnifiedFileStatus } from "../diff/unifiedPatch";
  import type { AddReviewCommentInput, ReviewComment, ReviewCommentSide } from "../diff/reviewComments";
  import type { ForgeReviewCapabilities, ForgeReviewThread } from "../forge/client";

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
    forgeThreads?: readonly ForgeReviewThread[];
    forgeCapabilities?: ForgeReviewCapabilities | null;
    forgeBusy?: boolean;
    onPostForgeComment?: (input: {
      path: string;
      line: number;
      side: "LEFT" | "RIGHT";
      body: string;
    }) => void | Promise<void>;
    onReplyForgeThread?: (thread: ForgeReviewThread, body: string) => void | Promise<void>;
    onToggleForgeThreadResolved?: (thread: ForgeReviewThread, resolved: boolean) => void | Promise<void>;
    onQueueBatchedComment?: (input: {
      path: string;
      line: number;
      side: "LEFT" | "RIGHT";
      body: string;
    }) => void;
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
    forgeThreads = [],
    forgeCapabilities = null,
    forgeBusy = false,
    onPostForgeComment,
    onReplyForgeThread,
    onToggleForgeThreadResolved,
    onQueueBatchedComment,
  }: Props = $props();

  let draftAnchor = $state<{
    filePath: string;
    lineNumber: number;
    side: ReviewCommentSide;
    snippet: string;
    rowKey: string;
  } | null>(null);
  let draftNote = $state("");
  let replyThreadId = $state<string | null>(null);
  let replyBody = $state("");

  function toForgeSide(side: ReviewCommentSide): "LEFT" | "RIGHT" {
    return side === "old" ? "LEFT" : "RIGHT";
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

  async function submitForgeDraftComment() {
    if (!draftAnchor || !onPostForgeComment || !draftNote.trim()) return;
    const payload = {
      path: draftAnchor.filePath,
      line: draftAnchor.lineNumber,
      side: toForgeSide(draftAnchor.side),
      body: draftNote.trim(),
    };
    await onPostForgeComment(payload);
    draftAnchor = null;
    draftNote = "";
  }

  function queueForgeBatchedComment() {
    if (!draftAnchor || !onQueueBatchedComment || !draftNote.trim()) return;
    onQueueBatchedComment({
      path: draftAnchor.filePath,
      line: draftAnchor.lineNumber,
      side: toForgeSide(draftAnchor.side),
      body: draftNote.trim(),
    });
    draftAnchor = null;
    draftNote = "";
  }

  async function submitReply(thread: ForgeReviewThread) {
    if (!onReplyForgeThread || !replyBody.trim()) return;
    await onReplyForgeThread(thread, replyBody.trim());
    replyThreadId = null;
    replyBody = "";
  }

  function commentsForLine(filePath: string, lineNumber: number, side: ReviewCommentSide): ReviewComment[] {
    return comments.filter(
      (c) => c.filePath === filePath && c.side === side && lineNumber >= c.startLine && lineNumber <= c.endLine,
    );
  }

  function forgeThreadsForLine(
    filePath: string,
    lineNumber: number,
    side: ReviewCommentSide,
  ): ForgeReviewThread[] {
    const targetSide = toForgeSide(side);
    return forgeThreads.filter((t) => {
      if (t.path !== filePath || t.is_outdated) return false;
      const anchorLine = t.line ?? t.original_line;
      if (anchorLine !== lineNumber) return false;
      const threadSide = t.side === "LEFT" ? "LEFT" : "RIGHT";
      return threadSide === targetSide;
    });
  }

  function outdatedForgeThreadsForFile(filePath: string): ForgeReviewThread[] {
    return forgeThreads.filter((t) => t.path === filePath && (t.is_outdated || t.line === null));
  }

  function fileCommentCount(filePath: string): number {
    return comments.filter((c) => c.filePath === filePath).length;
  }

  function fileThreadCount(filePath: string): number {
    return forgeThreads.filter((t) => t.path === filePath).length;
  }

  function canResolveThread(thread: ForgeReviewThread): boolean {
    return Boolean(
      forgeCapabilities?.supports_resolve &&
      onToggleForgeThreadResolved &&
      !thread.id.startsWith("rest-"),
    );
  }

  const canCommentOnLines = $derived(
    Boolean(onAddComment || (forgeCapabilities?.supports_inline_comments && onPostForgeComment)),
  );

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
      {#each indexedFiles as { file, key } (key)}
        {@const open = isExpanded(key)}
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
                {#each outdatedForgeThreadsForFile(file.path) as thread (thread.id)}
                  <div class="mx-3 my-1.5 rounded border border-border bg-surface/80 p-2 font-sans text-micro space-y-1.5" data-testid="unified-forge-thread">
                    <div class="flex flex-wrap items-center justify-between gap-2">
                      <span class="font-mono text-textMuted">
                        {thread.path}{thread.original_line ? `:${thread.original_line}` : ""}
                      </span>
                      <div class="flex items-center gap-1.5">
                        <span class="gp-chip" data-tone="warn">outdated</span>
                        {#if thread.is_resolved}
                          <span class="gp-chip" data-tone="ok">resolved</span>
                        {/if}
                        {#if canResolveThread(thread)}
                          <button
                            type="button"
                            class="gp-btn"
                            data-size="sm"
                            disabled={forgeBusy}
                            data-testid="forge-thread-resolve-btn"
                            onclick={() => void onToggleForgeThreadResolved?.(thread, !thread.is_resolved)}
                          >
                            {#if thread.is_resolved}
                              <RotateCcw size={11} /> Reopen
                            {:else}
                              <CheckCircle2 size={11} /> Resolve
                            {/if}
                          </button>
                        {/if}
                      </div>
                    </div>
                    {#each thread.comments as comment (comment.id)}
                      <div class="rounded bg-background/70 px-2 py-1 space-y-0.5">
                        <div class="flex items-center gap-2 text-textMuted">
                          <span class="font-medium text-textPrimary">{comment.author}</span>
                          {#if comment.created_at}<span class="font-mono">{comment.created_at}</span>{/if}
                        </div>
                        <p class="whitespace-pre-wrap break-words text-textPrimary">{comment.body}</p>
                      </div>
                    {/each}
                  </div>
                {/each}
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
                      {@const lineComments = lineNum > 0 ? commentsForLine(file.path, lineNum, side) : []}
                      {@const lineThreads = lineNum > 0 ? forgeThreadsForLine(file.path, lineNum, side) : []}
                      <div
                        class="group flex items-stretch whitespace-pre {line.kind === 'add'
                          ? 'bg-ok/10 text-text'
                          : line.kind === 'del'
                            ? 'bg-danger/10 text-text'
                            : line.kind === 'meta'
                              ? 'text-textMuted italic'
                              : 'text-textMuted'}"
                      >
                        {#if canCommentOnLines && lineNum > 0 && line.kind !== "meta"}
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
                        <div class="mx-4 my-1.5 rounded border border-border bg-surface p-2 font-sans text-micro space-y-1.5" data-testid="unified-forge-thread">
                          <div class="flex flex-wrap items-center justify-between gap-2">
                            <span class="font-mono text-textMuted">
                              {thread.path}:{thread.line ?? thread.original_line ?? ""} · {thread.side}
                            </span>
                            <div class="flex items-center gap-1.5">
                              {#if thread.is_resolved}
                                <span class="gp-chip" data-tone="ok">resolved</span>
                              {:else}
                                <span class="gp-chip" data-tone="accent">open</span>
                              {/if}
                              {#if canResolveThread(thread)}
                                <button
                                  type="button"
                                  class="gp-btn"
                                  data-size="sm"
                                  disabled={forgeBusy}
                                  data-testid="forge-thread-resolve-btn"
                                  onclick={() => void onToggleForgeThreadResolved?.(thread, !thread.is_resolved)}
                                >
                                  {#if thread.is_resolved}
                                    <RotateCcw size={11} /> Reopen
                                  {:else}
                                    <CheckCircle2 size={11} /> Resolve
                                  {/if}
                                </button>
                              {/if}
                              {#if forgeCapabilities?.supports_replies && onReplyForgeThread}
                                <button
                                  type="button"
                                  class="gp-btn"
                                  data-size="sm"
                                  data-variant="ghost"
                                  disabled={forgeBusy}
                                  data-testid="forge-thread-reply-btn"
                                  onclick={() => {
                                    replyThreadId = replyThreadId === thread.id ? null : thread.id;
                                    replyBody = "";
                                  }}
                                >
                                  <Reply size={11} /> Reply
                                </button>
                              {/if}
                            </div>
                          </div>
                          {#each thread.comments as comment (comment.id)}
                            <div class="rounded bg-background/70 px-2 py-1 space-y-0.5">
                              <div class="flex items-center gap-2 text-textMuted">
                                <span class="font-medium text-textPrimary">{comment.author}</span>
                                {#if comment.created_at}<span class="font-mono">{comment.created_at}</span>{/if}
                              </div>
                              <p class="whitespace-pre-wrap break-words text-textPrimary">{comment.body}</p>
                            </div>
                          {/each}
                          {#if replyThreadId === thread.id && forgeCapabilities?.supports_replies && onReplyForgeThread}
                            <div class="space-y-1.5 pt-1" data-testid="forge-thread-reply-composer">
                              <textarea
                                class="gp-field-multi w-full min-h-12 text-xs"
                                placeholder="Write a reply…"
                                aria-label={`Reply to thread on ${thread.path}`}
                                bind:value={replyBody}
                                disabled={forgeBusy}
                              ></textarea>
                              <div class="flex items-center justify-end gap-1.5">
                                <button
                                  type="button"
                                  class="gp-btn"
                                  data-size="sm"
                                  data-variant="ghost"
                                  onclick={() => {
                                    replyThreadId = null;
                                    replyBody = "";
                                  }}
                                >Cancel</button>
                                <button
                                  type="button"
                                  class="gp-btn"
                                  data-size="sm"
                                  data-variant="primary"
                                  disabled={forgeBusy || !replyBody.trim()}
                                  onclick={() => void submitReply(thread)}
                                >Post reply…</button>
                              </div>
                            </div>
                          {/if}
                        </div>
                      {/each}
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
                            placeholder="Write review comment or local agent note…"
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
                          <div class="flex flex-wrap items-center justify-end gap-1.5">
                            <button type="button" class="gp-btn" data-size="sm" data-variant="ghost" onclick={() => (draftAnchor = null)}>Cancel</button>
                            {#if onAddComment}
                              <button type="button" class="gp-btn" data-size="sm" disabled={!draftNote.trim()} onclick={submitDraftComment}>Add agent note</button>
                            {/if}
                            {#if forgeCapabilities?.supports_batched_review && onQueueBatchedComment}
                              <button
                                type="button"
                                class="gp-btn"
                                data-size="sm"
                                disabled={forgeBusy || !draftNote.trim()}
                                data-testid="unified-queue-batched-comment"
                                onclick={queueForgeBatchedComment}
                              >Queue in review</button>
                            {/if}
                            {#if forgeCapabilities?.supports_inline_comments && onPostForgeComment}
                              <button
                                type="button"
                                class="gp-btn"
                                data-size="sm"
                                data-variant="primary"
                                disabled={forgeBusy || !draftNote.trim()}
                                data-testid="unified-post-forge-comment"
                                onclick={() => void submitForgeDraftComment()}
                              >Post comment…</button>
                            {/if}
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
