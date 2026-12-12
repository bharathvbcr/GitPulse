<script lang="ts">
  import { ChevronDown, ChevronRight, FileDiff, Filter, MessageSquarePlus, Trash2 } from "@lucide/svelte";
  import { splitUnifiedPatch, type UnifiedFileStatus } from "../diff/unifiedPatch";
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
    reviewThreads?: readonly PullRequestReviewThread[];
    threadBusyId?: string | null;
    onAddComment?: (input: Omit<AddReviewCommentInput, "scopeKey">) => void;
    onRemoveComment?: (id: string) => void;
    onReplyThread?: (threadId: string, body: string) => Promise<boolean | void> | boolean | void;
    onToggleThreadResolved?: (threadId: string, resolved: boolean) => Promise<void> | void;
  }

  let {
    patch,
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
  }: Props = $props();

  let draftAnchor = $state<{
    filePath: string;
    lineNumber: number;
    side: ReviewCommentSide;
    snippet: string;
    rowKey: string;
  } | null>(null);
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
    const submittedDraft = replyDraft;
    const body = submittedDraft.trim();
    if (!body || !onReplyThread || threadBusyId !== null) return;
    const ok = await onReplyThread(threadId, body);
    if (ok !== false && replyingThreadId === threadId && replyDraft === submittedDraft) {
      replyingThreadId = null;
      replyDraft = "";
    }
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

  function commentsForLine(filePath: string, lineNumber: number, side: ReviewCommentSide): ReviewComment[] {
    return comments.filter(
      (c) => c.filePath === filePath && c.side === side && lineNumber >= c.startLine && lineNumber <= c.endLine,
    );
  }

  const MAX_LINES_PER_FILE = 400;
  const LINE_CHUNK_SIZE = 400;
  const MAX_RENDERED_LINES_PER_FILE = 2000;

  const files = $derived(splitUnifiedPatch(patch));

  const anchoredLineIndex = $derived.by(() => {
    const present = new Set<string>();
    for (const file of files) {
      let renderedLines = 0;
      for (const hunk of file.hunks) {
        if (renderedLines >= MAX_RENDERED_LINES_PER_FILE) break;
        for (const line of hunk.lines) {
          if (renderedLines >= MAX_RENDERED_LINES_PER_FILE) break;
          renderedLines += 1;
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
      } else {
        outdated.push(thread);
      }
    }
    return { byLine, outdated };
  });

  function threadsForDiffLine(
    filePath: string,
    kind: "add" | "del" | "ctx" | "meta",
    oldLine: number | null,
    newLine: number | null,
  ): PullRequestReviewThread[] {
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

  function fileCommentCount(filePath: string): number {
    let count = comments.filter((c) => c.filePath === filePath).length;
    for (const [key, list] of partitionedThreads.byLine.entries()) {
      if (key.startsWith(`${filePath}:`)) count += list.length;
    }
    return count;
  }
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
            {@const busyThread = threadBusyId !== null}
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
                      {@const lineThreads = threadsForDiffLine(file.path, line.kind, line.oldLine, line.newLine)}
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
                        {@const firstComment = thread.comments[0]}
                        {@const busyThread = threadBusyId !== null}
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
                      {/each}
                      {#each lineComments as c (c.id)}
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
