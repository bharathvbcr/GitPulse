<script lang="ts">
  import { ChevronDown, ChevronRight, FileDiff, Filter, MessageSquarePlus, Trash2 } from "@lucide/svelte";
  import { splitUnifiedPatch, type UnifiedDiffLine, type UnifiedFileStatus, type UnifiedPatchFile } from "../diff/unifiedPatch";
  import type { AddReviewCommentInput, ReviewComment, ReviewCommentSide } from "../diff/reviewComments";
  import type { PullRequestReviewThread } from "../github/types";
  import { formatRelativeTime } from "../format";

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
    threads?: readonly PullRequestReviewThread[];
    threadFilter?: "all" | "unresolved";
    busyThreadIds?: ReadonlySet<string>;
    onReplyThread?: (thread: PullRequestReviewThread, body: string) => void | boolean | Promise<void | boolean>;
    onToggleResolveThread?: (thread: PullRequestReviewThread) => void | Promise<void>;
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
    threads = [],
    threadFilter = "all",
    busyThreadIds = new Set<string>(),
    onReplyThread,
    onToggleResolveThread,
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

  const visibleThreads = $derived(
    threadFilter === "unresolved" ? threads.filter((t) => !t.is_resolved) : threads,
  );

  let replyDrafts = $state<Record<string, string>>({});
  let outdatedOpenMap = $state<Record<string, boolean>>({});

  function formatIsoRelative(iso: string): string {
    if (!iso) return "";
    const ms = Date.parse(iso);
    if (Number.isNaN(ms)) return "";
    return formatRelativeTime(Math.floor(ms / 1000));
  }

  function fileThreadCount(filePath: string): number {
    return visibleThreads.filter((t) => t.path === filePath).length;
  }

  function anchoredLineSet(file: UnifiedPatchFile): Set<string> {
    const keys = new Set<string>();
    for (const hunk of file.hunks) {
      for (const line of hunk.lines) {
        if (line.kind === "meta") continue;
        if (line.oldLine !== null && (line.kind === "del" || line.kind === "ctx")) {
          keys.add(`LEFT:${line.oldLine}`);
        }
        if (line.newLine !== null && (line.kind === "add" || line.kind === "ctx")) {
          keys.add(`RIGHT:${line.newLine}`);
        }
      }
    }
    return keys;
  }

  function threadsForLine(filePath: string, line: UnifiedDiffLine): PullRequestReviewThread[] {
    if (line.kind === "meta") return [];
    return visibleThreads.filter((t) => {
      if (t.path !== filePath || t.is_outdated || t.line === null) return false;
      if (t.diff_side === "LEFT") {
        return (line.kind === "del" || line.kind === "ctx") && line.oldLine === t.line;
      }
      return (line.kind === "add" || line.kind === "ctx") && line.newLine === t.line;
    });
  }

  function outdatedThreadsForFile(file: UnifiedPatchFile): PullRequestReviewThread[] {
    const anchored = anchoredLineSet(file);
    return visibleThreads.filter((t) => {
      if (t.path !== file.path) return false;
      if (t.is_outdated || t.line === null) return true;
      const side = t.diff_side === "LEFT" ? "LEFT" : "RIGHT";
      return !anchored.has(`${side}:${t.line}`);
    });
  }

  async function submitThreadReply(thread: PullRequestReviewThread) {
    if (!onReplyThread || busyThreadIds.has(thread.id)) return;
    const body = (replyDrafts[thread.id] ?? "").trim();
    if (!body) return;
    const outcome = await onReplyThread(thread, body);
    if (outcome !== false) {
      replyDrafts = { ...replyDrafts, [thread.id]: "" };
    }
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

{#snippet reviewThreadCard(thread: PullRequestReviewThread)}
  {@const rootComment = thread.comments[0]}
  {@const replies = thread.comments.slice(1)}
  {@const isBusy = busyThreadIds.has(thread.id)}
  {@const replyValue = replyDrafts[thread.id] ?? ""}
  <div
    class="mx-4 my-1.5 rounded-lg border border-border bg-surface overflow-hidden font-sans text-micro text-textPrimary"
    data-testid="unified-review-thread"
    data-thread-id={thread.id}
  >
    <div class="flex flex-wrap items-center justify-between gap-2 bg-background/60 px-3 py-1.5">
      <div class="flex flex-wrap items-center gap-1.5 min-w-0">
        <span class="font-medium text-textPrimary">{rootComment?.author || "reviewer"}</span>
        {#if rootComment?.created_at}
          <span class="text-textMuted">· {formatIsoRelative(rootComment.created_at)}</span>
        {/if}
        <span
          class="gp-chip"
          data-tone={thread.is_resolved ? "ok" : "danger"}
          data-testid="unified-thread-status"
        >
          {thread.is_resolved ? "Resolved" : "Unresolved"}
        </span>
        {#if thread.is_outdated}
          <span class="gp-chip" data-tone="neutral">Outdated</span>
        {/if}
        {#if thread.is_outdated && thread.original_line}
          <span class="font-mono text-textMuted">line {thread.original_line}</span>
        {/if}
      </div>
      {#if onToggleResolveThread}
        <button
          type="button"
          class="gp-btn shrink-0"
          data-size="sm"
          disabled={isBusy}
          data-testid="unified-thread-resolve-btn"
          onclick={() => void onToggleResolveThread(thread)}
        >
          {thread.is_resolved ? "Unresolve thread" : "Resolve thread"}
        </button>
      {/if}
    </div>
    <div class="p-3 space-y-2">
      {#if rootComment}
        <p class="whitespace-pre-wrap break-words text-textPrimary/95 leading-relaxed">{rootComment.body}</p>
      {/if}
      {#if replies.length > 0}
        <div class="space-y-1.5 pl-2">
          {#each replies as reply (reply.id)}
            <div class="space-y-0.5 rounded bg-background/40 px-2.5 py-1.5" data-testid="unified-thread-reply">
              <div class="flex items-center gap-1.5">
                <span class="font-medium text-textPrimary">{reply.author || "reviewer"}</span>
                {#if reply.created_at}
                  <span class="text-textMuted">· {formatIsoRelative(reply.created_at)}</span>
                {/if}
              </div>
              <p class="whitespace-pre-wrap break-words text-textPrimary/85 leading-relaxed">{reply.body}</p>
            </div>
          {/each}
        </div>
      {/if}
      {#if onReplyThread}
        <div class="flex items-center gap-1.5 pt-0.5">
          <input
            type="text"
            class="gp-field flex-1 min-w-0 text-micro"
            placeholder="Reply to thread…"
            aria-label={`Reply to thread on ${thread.path}`}
            value={replyValue}
            disabled={isBusy}
            oninput={(e) => {
              replyDrafts = { ...replyDrafts, [thread.id]: e.currentTarget.value };
            }}
            onkeydown={(e) => {
              if (e.key === "Enter" && !e.shiftKey) {
                e.preventDefault();
                void submitThreadReply(thread);
              }
            }}
          />
          <button
            type="button"
            class="gp-btn shrink-0"
            data-size="sm"
            disabled={isBusy || !replyValue.trim()}
            data-testid="unified-thread-reply-btn"
            onclick={() => void submitThreadReply(thread)}
          >
            Reply
          </button>
        </div>
      {/if}
    </div>
  </div>
{/snippet}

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
            {@const outdatedThreads = outdatedThreadsForFile(file)}
            {#if outdatedThreads.length > 0}
              {@const outdatedOpen = outdatedOpenMap[key] ?? false}
              <div class="bg-surface/60" data-testid="unified-outdated-threads-banner">
                <button
                  type="button"
                  class="w-full flex items-center justify-between gap-2 px-3 py-1.5 text-left text-micro text-textMuted hover:text-textPrimary transition-colors"
                  aria-expanded={outdatedOpen}
                  onclick={() => {
                    outdatedOpenMap = { ...outdatedOpenMap, [key]: !outdatedOpen };
                  }}
                >
                  <span class="flex items-center gap-1.5">
                    {#if outdatedOpen}
                      <ChevronDown size={12} class="shrink-0" />
                    {:else}
                      <ChevronRight size={12} class="shrink-0" />
                    {/if}
                    <span>{outdatedThreads.length} outdated or unanchored thread{outdatedThreads.length === 1 ? "" : "s"}</span>
                  </span>
                  <span class="gp-chip" data-tone="neutral">{outdatedOpen ? "Hide" : "Show"}</span>
                </button>
                {#if outdatedOpen}
                  <div class="pb-2">
                    {#each outdatedThreads as thread (thread.id)}
                      {@render reviewThreadCard(thread)}
                    {/each}
                  </div>
                {/if}
              </div>
            {/if}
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
                      {@const lineComments = lineNum > 0 ? commentsForLine(file.path, lineNum, side) : []}
                      {@const lineThreads = threadsForLine(file.path, line)}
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
                        {@render reviewThreadCard(thread)}
                      {/each}
                      {#each lineComments as c (c.id)}
                        <div class="mx-4 my-1.5 flex items-start justify-between gap-2 rounded-lg border border-accent/35 bg-accent/10 px-3 py-2 font-sans text-micro text-textPrimary" data-testid="unified-inline-comment">
                          <div class="min-w-0 flex-1">
                            <div class="flex items-center gap-1.5">
                              <span class="gp-chip" data-tone="accent">Draft</span>
                              <span class="font-mono text-accent">{c.filePath}:{c.startLine}{c.endLine > c.startLine ? `-${c.endLine}` : ""}</span>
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
                      {/each}
                      {#if draftAnchor?.rowKey === rowKey}
                        <div class="mx-4 my-1.5 rounded-lg border border-accent/35 bg-surface p-2.5 font-sans space-y-1.5" data-testid="unified-comment-composer">
                          <div class="text-micro font-mono text-textMuted">
                            Comment on {draftAnchor.filePath}:{draftAnchor.lineNumber}
                          </div>
                          <textarea
                            class="gp-field-multi w-full min-h-12 text-xs"
                            placeholder="Write review comment…"
                            aria-label={`Review comment for ${draftAnchor.filePath}:${draftAnchor.lineNumber}`}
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
