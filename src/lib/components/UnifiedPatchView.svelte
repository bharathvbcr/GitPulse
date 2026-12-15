<script lang="ts">
  import { CheckCircle2, ChevronDown, ChevronRight, FileDiff, Filter, MessageSquare, MessageSquarePlus, Reply, RotateCcw, Trash2 } from "@lucide/svelte";
  import { splitUnifiedPatch, type UnifiedFileStatus, type UnifiedPatchFile } from "../diff/unifiedPatch";
  import type {
    AddReviewCommentInput,
    ReviewComment,
    ReviewCommentSide,
    ReviewCommentTarget,
  } from "../diff/reviewComments";
  import type { PullRequestReviewThread } from "../github/types";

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
    allowGitHubTarget?: boolean;
    defaultCommentTarget?: ReviewCommentTarget;
    remoteThreads?: readonly PullRequestReviewThread[];
    busyThreadIds?: ReadonlySet<string>;
    onReplyThread?: (threadId: string, body: string) => void | Promise<void>;
    onToggleResolveThread?: (threadId: string, resolved: boolean) => void | Promise<void>;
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
    allowGitHubTarget = false,
    defaultCommentTarget = "agent",
    remoteThreads = [],
    busyThreadIds,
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
  let draftEndLine = $state<number>(1);
  let draftTarget = $state<ReviewCommentTarget>("agent");
  let draftNote = $state("");

  let activeReplyThreadId = $state<string | null>(null);
  let replyDraftBody = $state("");

  function submitDraftComment() {
    if (!draftAnchor || !onAddComment || !draftNote.trim()) return;
    const endLine = Math.max(draftAnchor.lineNumber, Math.floor(draftEndLine || draftAnchor.lineNumber));
    onAddComment({
      filePath: draftAnchor.filePath,
      startLine: draftAnchor.lineNumber,
      endLine,
      side: draftAnchor.side,
      target: allowGitHubTarget ? draftTarget : "agent",
      snippet: draftAnchor.snippet,
      note: draftNote.trim(),
    });
    draftAnchor = null;
    draftNote = "";
  }

  async function submitThreadReply(threadId: string) {
    const trimmed = replyDraftBody.trim();
    if (!trimmed || !onReplyThread) return;
    await onReplyThread(threadId, trimmed);
    activeReplyThreadId = null;
    replyDraftBody = "";
  }

  function commentsForLine(filePath: string, lineNumber: number, side: ReviewCommentSide): ReviewComment[] {
    return comments.filter(
      (c) => c.filePath === filePath && c.side === side && lineNumber >= c.startLine && lineNumber <= c.endLine,
    );
  }

  function threadSideMatches(thread: PullRequestReviewThread, side: ReviewCommentSide): boolean {
    if (thread.diff_side.toUpperCase() === "LEFT") return side === "old";
    return side !== "old";
  }

  function threadsForLine(
    filePath: string,
    lineNumber: number,
    side: ReviewCommentSide,
  ): PullRequestReviewThread[] {
    if (remoteThreads.length === 0) return [];
    return remoteThreads.filter(
      (t) =>
        t.path === filePath &&
        !t.is_outdated &&
        t.line === lineNumber &&
        threadSideMatches(t, side),
    );
  }

  function unmatchedThreadsForFile(file: UnifiedPatchFile): PullRequestReviewThread[] {
    if (remoteThreads.length === 0) return [];
    const fileThreads = remoteThreads.filter((t) => t.path === file.path);
    if (fileThreads.length === 0) return [];
    const shownKeys = new Set<string>();
    for (const hunk of file.hunks) {
      for (const line of hunk.lines) {
        if (line.kind === "meta") continue;
        const side: ReviewCommentSide = line.kind === "del" ? "old" : line.kind === "add" ? "new" : "ctx";
        const num = side === "old" ? (line.oldLine ?? 0) : (line.newLine ?? line.oldLine ?? 0);
        if (num > 0) shownKeys.add(`${side === "old" ? "LEFT" : "RIGHT"}:${num}`);
      }
    }
    return fileThreads.filter((t) => {
      if (t.is_outdated || t.line === null) return true;
      const sideKey = t.diff_side.toUpperCase() === "LEFT" ? "LEFT" : "RIGHT";
      return !shownKeys.has(`${sideKey}:${t.line}`);
    });
  }

  function fileCommentCount(filePath: string): number {
    return comments.filter((c) => c.filePath === filePath).length;
  }

  function fileThreadCount(filePath: string): number {
    return remoteThreads.filter((t) => t.path === filePath).length;
  }

  function threadLineLabel(thread: PullRequestReviewThread): string {
    if (thread.line === null) return thread.path;
    if (thread.start_line && thread.start_line < thread.line) {
      return `L${thread.start_line}-L${thread.line}`;
    }
    return `L${thread.line}`;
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

          {#snippet threadCard(thread: PullRequestReviewThread)}
            {@const threadBusy = busyThreadIds?.has(thread.id) ?? false}
            {@const hasPending = thread.comments.some((c) => c.is_pending)}
            <div
              class="mx-4 my-1.5 rounded border {thread.is_resolved
                ? 'border-border/65 bg-background/70 opacity-80'
                : hasPending
                  ? 'border-warn/35 bg-warn/10'
                  : 'border-border bg-surface/90'} px-2.5 py-2 font-sans text-micro text-textPrimary space-y-1.5"
              data-testid="unified-remote-thread"
              data-thread-id={thread.id}
            >
              <div class="flex flex-wrap items-center justify-between gap-1.5">
                <div class="flex flex-wrap items-center gap-1.5 font-mono text-meta text-textMuted">
                  <MessageSquare size={11} class="shrink-0" />
                  <span>{threadLineLabel(thread)}</span>
                  {#if hasPending}
                    <span class="gp-chip" data-tone="warn" data-testid="unified-thread-pending-badge">Pending</span>
                  {/if}
                  {#if thread.is_outdated}
                    <span class="gp-chip" data-tone="neutral" data-testid="unified-thread-outdated-badge">Outdated</span>
                  {/if}
                  {#if thread.is_resolved}
                    <span class="gp-chip" data-tone="ok" data-testid="unified-thread-resolved-badge">Resolved</span>
                  {/if}
                </div>
                <div class="flex items-center gap-1">
                  {#if onReplyThread}
                    <button
                      type="button"
                      class="gp-btn"
                      data-size="sm"
                      data-variant="ghost"
                      disabled={threadBusy}
                      data-testid="unified-thread-reply-btn"
                      onclick={() => {
                        if (activeReplyThreadId === thread.id) {
                          activeReplyThreadId = null;
                          replyDraftBody = "";
                        } else {
                          activeReplyThreadId = thread.id;
                          replyDraftBody = "";
                        }
                      }}
                    >
                      <Reply size={11} />
                      <span>Reply</span>
                    </button>
                  {/if}
                  {#if onToggleResolveThread}
                    <button
                      type="button"
                      class="gp-btn"
                      data-size="sm"
                      data-variant="ghost"
                      disabled={threadBusy}
                      data-testid="unified-thread-resolve-btn"
                      onclick={() => void onToggleResolveThread?.(thread.id, !thread.is_resolved)}
                    >
                      {#if thread.is_resolved}
                        <RotateCcw size={11} />
                        <span>Unresolve</span>
                      {:else}
                        <CheckCircle2 size={11} />
                        <span>Resolve</span>
                      {/if}
                    </button>
                  {/if}
                </div>
              </div>
              <div class="space-y-1.5">
                {#each thread.comments as comment (comment.id)}
                  <div class="rounded border border-border/35 bg-background/60 px-2 py-1.5">
                    <div class="flex items-center justify-between gap-2 text-meta text-textMuted font-mono">
                      <span class="font-medium text-textPrimary">{comment.author}</span>
                      {#if comment.is_pending}
                        <span class="gp-chip" data-tone="warn">Pending draft</span>
                      {/if}
                    </div>
                    <p class="mt-0.5 whitespace-pre-wrap break-words text-textPrimary">{comment.body}</p>
                  </div>
                {/each}
              </div>
              {#if activeReplyThreadId === thread.id && onReplyThread}
                <div class="space-y-1.5 pt-1" data-testid="unified-thread-reply-composer">
                  <textarea
                    class="gp-field-multi w-full min-h-12 text-xs"
                    placeholder="Write a reply to this thread…"
                    aria-label={`Reply to thread ${thread.id}`}
                    bind:value={replyDraftBody}
                    disabled={threadBusy}
                    onkeydown={(e) => {
                      if ((e.metaKey || e.ctrlKey) && e.key === "Enter") {
                        e.preventDefault();
                        void submitThreadReply(thread.id);
                      } else if (e.key === "Escape") {
                        e.preventDefault();
                        activeReplyThreadId = null;
                        replyDraftBody = "";
                      }
                    }}
                  ></textarea>
                  <div class="flex items-center justify-end gap-1.5">
                    <button
                      type="button"
                      class="gp-btn"
                      data-size="sm"
                      data-variant="ghost"
                      disabled={threadBusy}
                      onclick={() => {
                        activeReplyThreadId = null;
                        replyDraftBody = "";
                      }}
                    >
                      Cancel
                    </button>
                    <button
                      type="button"
                      class="gp-btn"
                      data-size="sm"
                      data-variant="primary"
                      disabled={threadBusy || !replyDraftBody.trim()}
                      onclick={() => void submitThreadReply(thread.id)}
                    >
                      Reply…
                    </button>
                  </div>
                </div>
              {/if}
            </div>
          {/snippet}

          {#if open}
            {@const fileUnmatchedThreads = unmatchedThreadsForFile(file)}
            {#if fileUnmatchedThreads.length > 0}
              <div class="mb-1 bg-background/40 py-1.5" data-testid="unified-outdated-threads">
                <div class="px-4 pb-1 font-sans text-micro text-textMuted">
                  Outdated or off-hunk review threads ({fileUnmatchedThreads.length})
                </div>
                {#each fileUnmatchedThreads as thread (thread.id)}
                  {@render threadCard(thread)}
                {/each}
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
                              draftEndLine = lineNum;
                              draftTarget = allowGitHubTarget ? defaultCommentTarget : "agent";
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
                        {@render threadCard(thread)}
                      {/each}
                      {#each lineComments as c (c.id)}
                        <div class="mx-4 my-1 flex items-start justify-between gap-2 rounded border {c.target === 'github' ? 'border-warn/35 bg-warn/10' : 'border-accent/35 bg-accent/10'} px-2.5 py-1.5 font-sans text-micro text-textPrimary" data-testid="unified-inline-comment">
                          <div class="min-w-0 flex-1">
                            <div class="flex flex-wrap items-center gap-1.5">
                              <span class="font-mono text-accent">{c.filePath}:{c.startLine}{c.endLine > c.startLine ? `-${c.endLine}` : ""}</span>
                              {#if allowGitHubTarget}
                                <span
                                  class="gp-chip"
                                  data-tone={c.target === "github" ? "warn" : "accent"}
                                  data-testid="unified-comment-target"
                                >
                                  {c.target === "github" ? "GitHub draft" : "Agent"}
                                </span>
                              {/if}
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
                      {#if draftAnchor?.rowKey === rowKey}
                        <div class="mx-4 my-1 rounded border border-accent/35 bg-surface p-2 font-sans space-y-1.5" data-testid="unified-comment-composer">
                          <div class="flex flex-wrap items-center justify-between gap-2 text-micro font-mono text-textMuted">
                            <span>
                              Comment on {draftAnchor.filePath}:{draftAnchor.lineNumber}{draftEndLine > draftAnchor.lineNumber ? `-${draftEndLine}` : ""}
                            </span>
                            {#if allowGitHubTarget}
                              <div class="flex items-center gap-2 font-sans">
                                <label class="flex items-center gap-1 text-meta">
                                  <span>End line</span>
                                  <input
                                    type="number"
                                    min={draftAnchor.lineNumber}
                                    bind:value={draftEndLine}
                                    aria-label="End line for review comment"
                                    class="w-16 rounded border border-border bg-background px-1.5 py-0.5 font-mono text-micro text-textPrimary"
                                  />
                                </label>
                                <div class="gp-segmented inline-flex p-0.5!" role="group" aria-label="Comment destination">
                                  <button
                                    type="button"
                                    class="gp-seg-btn px-2! text-micro"
                                    data-active={draftTarget === "github" ? "true" : "false"}
                                    data-testid="unified-target-github"
                                    onclick={() => (draftTarget = "github")}
                                  >
                                    GitHub
                                  </button>
                                  <button
                                    type="button"
                                    class="gp-seg-btn px-2! text-micro"
                                    data-active={draftTarget === "agent" ? "true" : "false"}
                                    data-testid="unified-target-agent"
                                    onclick={() => (draftTarget = "agent")}
                                  >
                                    Agent
                                  </button>
                                </div>
                              </div>
                            {/if}
                          </div>
                          <textarea
                            class="gp-field-multi w-full min-h-12 text-xs"
                            placeholder={allowGitHubTarget && draftTarget === "github"
                              ? "Write inline comment for GitHub review batch…"
                              : "Write review note for the agent…"}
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
                            <button type="button" class="gp-btn" data-size="sm" data-variant="primary" disabled={!draftNote.trim()} onclick={submitDraftComment}>
                              {allowGitHubTarget && draftTarget === "github" ? "Queue for GitHub" : "Add comment"}
                            </button>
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
