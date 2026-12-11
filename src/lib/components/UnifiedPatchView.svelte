<script lang="ts">
  import { ChevronDown, ChevronRight, Code2, FileDiff, Filter, MessageSquarePlus, Trash2 } from "@lucide/svelte";
  import { splitUnifiedPatch, type UnifiedFileStatus } from "../diff/unifiedPatch";
  import type { AddReviewCommentInput, ReviewComment, ReviewCommentSide } from "../diff/reviewComments";
  import type { PrReviewThread } from "../github/types";
  import { formatSuggestionBlock, parseSuggestionBlocks } from "../github/reviewSuggestions";

  interface Props {
    patch: string;
    truncated?: boolean;
    redacted?: boolean;
    totalBytes?: number;
    emptyMessage?: string;
    defaultExpandLimit?: number;
    comments?: readonly ReviewComment[];
    threads?: readonly PrReviewThread[];
    threadBusyId?: string | null;
    onAddComment?: (input: Omit<AddReviewCommentInput, "scopeKey">) => void;
    onRemoveComment?: (id: string) => void;
    onReplyThread?: (threadId: string, body: string) => Promise<boolean> | boolean;
    onToggleResolveThread?: (threadId: string, resolved: boolean) => Promise<boolean> | boolean;
  }

  let {
    patch,
    truncated = false,
    redacted = false,
    totalBytes,
    emptyMessage = "No textual changes in this diff.",
    defaultExpandLimit = 6,
    comments = [],
    threads = [],
    threadBusyId = null,
    onAddComment,
    onRemoveComment,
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
  let outdatedOpen = $state(false);
  let replyingThreadId = $state<string | null>(null);
  let replyDraft = $state("");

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

  function insertDraftSuggestion() {
    if (!draftAnchor) return;
    const block = formatSuggestionBlock(draftAnchor.snippet);
    draftNote = draftNote.trim() ? `${draftNote.trimEnd()}\n\n${block}` : block;
  }

  function insertReplySuggestion(snippet = "") {
    const block = formatSuggestionBlock(snippet);
    replyDraft = replyDraft.trim() ? `${replyDraft.trimEnd()}\n\n${block}` : block;
  }

  async function submitThreadReply(threadId: string) {
    const body = replyDraft.trim();
    if (!body || !onReplyThread) return;
    const ok = await onReplyThread(threadId, body);
    if (ok) {
      replyingThreadId = null;
      replyDraft = "";
    }
  }

  function threadSideMatches(diffSide: string, side: ReviewCommentSide): boolean {
    const normalized = diffSide.toUpperCase();
    if (normalized === "LEFT") return side === "old";
    return side === "new" || side === "ctx";
  }

  function formatShortTime(iso: string): string {
    if (!iso) return "";
    const parsed = Date.parse(iso);
    if (Number.isNaN(parsed)) return iso;
    const diffMs = Date.now() - parsed;
    const mins = Math.floor(diffMs / 60_000);
    if (mins < 1) return "just now";
    if (mins < 60) return `${mins}m ago`;
    const hours = Math.floor(mins / 60);
    if (hours < 24) return `${hours}h ago`;
    const days = Math.floor(hours / 24);
    return `${days}d ago`;
  }

  function commentsForLine(filePath: string, lineNumber: number, side: ReviewCommentSide): ReviewComment[] {
    return comments.filter(
      (c) => c.filePath === filePath && c.side === side && lineNumber >= c.startLine && lineNumber <= c.endLine,
    );
  }

  const files = $derived(splitUnifiedPatch(patch));

  const visibleLineKeys = $derived.by(() => {
    const set = new Set<string>();
    for (const file of files) {
      for (const hunk of file.hunks) {
        for (const line of hunk.lines) {
          if (line.kind === "meta") continue;
          const side: ReviewCommentSide = line.kind === "del" ? "old" : line.kind === "add" ? "new" : "ctx";
          const lineNum = side === "old" ? (line.oldLine ?? 0) : (line.newLine ?? line.oldLine ?? 0);
          if (lineNum > 0) {
            const normalizedSide = side === "old" ? "LEFT" : "RIGHT";
            set.add(`${file.path}:${normalizedSide}:${lineNum}`);
          }
        }
      }
    }
    return set;
  });

  const partitionedThreads = $derived.by(() => {
    const active: PrReviewThread[] = [];
    const outdated: PrReviewThread[] = [];
    for (const thread of threads) {
      const normalizedSide = thread.diff_side.toUpperCase() === "LEFT" ? "LEFT" : "RIGHT";
      const anchored =
        !thread.is_outdated &&
        thread.line !== null &&
        thread.line > 0 &&
        visibleLineKeys.has(`${thread.path}:${normalizedSide}:${thread.line}`);
      if (anchored) active.push(thread);
      else outdated.push(thread);
    }
    return { active, outdated };
  });

  function threadsForLine(filePath: string, lineNumber: number, side: ReviewCommentSide): PrReviewThread[] {
    return partitionedThreads.active.filter(
      (t) => t.path === filePath && t.line === lineNumber && threadSideMatches(t.diff_side, side),
    );
  }

  function fileCommentCount(filePath: string): number {
    const draftCount = comments.filter((c) => c.filePath === filePath).length;
    const threadCount = partitionedThreads.active.filter((t) => t.path === filePath).length;
    return draftCount + threadCount;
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

  {#if partitionedThreads.outdated.length > 0}
    <div class="rounded border border-border bg-surface/60 overflow-hidden" data-testid="unified-outdated-threads">
      <button
        type="button"
        class="w-full flex items-center gap-1.5 px-2.5 py-1.5 text-left text-micro text-textMuted hover:text-textPrimary transition-colors"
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
        <div class="p-2 pt-1 space-y-2">
          {#each partitionedThreads.outdated as thread (thread.id)}
            {@const isBusy = threadBusyId === thread.id}
            <div class="rounded border border-border bg-background/80 p-2 space-y-1.5 font-sans" data-testid="unified-outdated-thread-card">
              <div class="flex flex-wrap items-center justify-between gap-2">
                <div class="flex flex-wrap items-center gap-1.5 min-w-0">
                  <span class="font-mono text-micro text-textPrimary truncate">
                    {thread.path}{thread.line ? `:${thread.line}` : ""}
                  </span>
                  <span class="gp-chip" data-tone={thread.is_resolved ? "ok" : "neutral"}>
                    {thread.is_resolved ? "Resolved" : "Unresolved"}
                  </span>
                  {#if thread.is_outdated}
                    <span class="gp-chip" data-tone="warn">Outdated</span>
                  {/if}
                </div>
                <div class="flex items-center gap-1.5 shrink-0">
                  {#if onReplyThread}
                    <button
                      type="button"
                      class="gp-btn"
                      data-size="sm"
                      disabled={isBusy}
                      onclick={() => {
                        replyingThreadId = thread.id;
                        replyDraft = "";
                      }}
                    >
                      Reply
                    </button>
                  {/if}
                  {#if onToggleResolveThread && !thread.is_resolved && thread.viewer_can_resolve}
                    <button
                      type="button"
                      class="gp-btn"
                      data-size="sm"
                      disabled={isBusy}
                      onclick={() => void onToggleResolveThread?.(thread.id, true)}
                    >
                      Resolve
                    </button>
                  {:else if onToggleResolveThread && thread.is_resolved && thread.viewer_can_unresolve}
                    <button
                      type="button"
                      class="gp-btn"
                      data-size="sm"
                      disabled={isBusy}
                      onclick={() => void onToggleResolveThread?.(thread.id, false)}
                    >
                      Unresolve
                    </button>
                  {/if}
                </div>
              </div>
              {#each thread.comments as comment (comment.id)}
                <div class="space-y-0.5 text-micro text-textPrimary/90">
                  <div class="text-textMuted">
                    <span class="font-medium text-textPrimary">@{comment.author}</span>
                    {#if comment.created_at}<span> · {formatShortTime(comment.created_at)}</span>{/if}
                  </div>
                  {#each parseSuggestionBlocks(comment.body) as part, partIdx (partIdx)}
                    {#if part.kind === "suggestion"}
                      <div class="rounded border border-ok/35 bg-ok/10 overflow-hidden">
                        <div class="bg-ok/15 px-2 py-0.5 font-mono text-ok">Suggested change</div>
                        <pre class="overflow-x-auto px-2 py-1 font-mono text-textPrimary">{part.code}</pre>
                      </div>
                    {:else}
                      <p class="whitespace-pre-wrap break-words">{part.text}</p>
                    {/if}
                  {/each}
                </div>
              {/each}
              {#if replyingThreadId === thread.id}
                <div class="pt-1 space-y-1.5" data-testid="unified-thread-reply-composer">
                  <textarea
                    class="gp-field-multi w-full min-h-12 text-xs"
                    placeholder="Write a reply…"
                    aria-label={`Reply to thread on ${thread.path}`}
                    bind:value={replyDraft}
                    disabled={isBusy}
                  ></textarea>
                  <div class="flex items-center justify-end gap-1.5">
                    <button type="button" class="gp-btn" data-size="sm" data-variant="ghost" disabled={isBusy} onclick={() => (replyingThreadId = null)}>Cancel</button>
                    <button type="button" class="gp-btn" data-size="sm" data-variant="primary" disabled={isBusy || !replyDraft.trim()} onclick={() => void submitThreadReply(thread.id)}>Post reply</button>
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
                        {@const isBusy = threadBusyId === thread.id}
                        {@const first = thread.comments[0]}
                        <div class="mx-4 my-1.5 rounded-lg border border-border bg-surface p-2.5 font-sans text-micro text-textPrimary space-y-2" data-testid="unified-inline-thread" data-thread-id={thread.id}>
                          <div class="flex flex-wrap items-center justify-between gap-2">
                            <div class="flex flex-wrap items-center gap-1.5">
                              {#if first}
                                <span class="font-medium text-textPrimary">@{first.author}</span>
                                {#if first.created_at}
                                  <span class="text-textMuted">· {formatShortTime(first.created_at)}</span>
                                {/if}
                              {/if}
                              <span class="gp-chip" data-tone={thread.is_resolved ? "ok" : "neutral"}>
                                {thread.is_resolved ? "Resolved" : "Unresolved"}
                              </span>
                            </div>
                            <div class="flex items-center gap-1.5 shrink-0">
                              {#if onReplyThread}
                                <button
                                  type="button"
                                  class="gp-btn"
                                  data-size="sm"
                                  disabled={isBusy}
                                  data-testid="unified-thread-reply-btn"
                                  onclick={() => {
                                    replyingThreadId = thread.id;
                                    replyDraft = "";
                                  }}
                                >
                                  Reply
                                </button>
                              {/if}
                              {#if onToggleResolveThread && !thread.is_resolved && thread.viewer_can_resolve}
                                <button
                                  type="button"
                                  class="gp-btn"
                                  data-size="sm"
                                  disabled={isBusy}
                                  data-testid="unified-thread-resolve-btn"
                                  onclick={() => void onToggleResolveThread?.(thread.id, true)}
                                >
                                  Resolve
                                </button>
                              {:else if onToggleResolveThread && thread.is_resolved && thread.viewer_can_unresolve}
                                <button
                                  type="button"
                                  class="gp-btn"
                                  data-size="sm"
                                  disabled={isBusy}
                                  data-testid="unified-thread-unresolve-btn"
                                  onclick={() => void onToggleResolveThread?.(thread.id, false)}
                                >
                                  Unresolve
                                </button>
                              {/if}
                            </div>
                          </div>
                          <div class="space-y-1.5">
                            {#each thread.comments as comment, cIdx (comment.id)}
                              <div class={cIdx > 0 ? "pt-1.5 space-y-0.5" : "space-y-0.5"}>
                                {#if cIdx > 0}
                                  <div class="text-textMuted">
                                    <span class="font-medium text-textPrimary">@{comment.author}</span>
                                    {#if comment.created_at}<span> · {formatShortTime(comment.created_at)}</span>{/if}
                                  </div>
                                {/if}
                                {#each parseSuggestionBlocks(comment.body) as part, partIdx (partIdx)}
                                  {#if part.kind === "suggestion"}
                                    <div class="rounded border border-ok/35 bg-ok/10 overflow-hidden" data-testid="review-suggestion-block">
                                      <div class="bg-ok/15 px-2 py-0.5 font-mono text-ok">Suggested change</div>
                                      <pre class="overflow-x-auto px-2 py-1 font-mono text-textPrimary">{part.code}</pre>
                                    </div>
                                  {:else}
                                    <p class="whitespace-pre-wrap break-words text-textPrimary/90">{part.text}</p>
                                  {/if}
                                {/each}
                              </div>
                            {/each}
                          </div>
                          {#if replyingThreadId === thread.id}
                            <div class="rounded border border-accent/35 bg-background p-2 space-y-1.5" data-testid="unified-thread-reply-composer">
                              <textarea
                                class="gp-field-multi w-full min-h-12 text-xs"
                                placeholder="Write a reply…"
                                aria-label={`Reply to thread on ${file.path}:${lineNum}`}
                                bind:value={replyDraft}
                                disabled={isBusy}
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
                              <div class="flex items-center justify-between gap-2">
                                <button
                                  type="button"
                                  class="gp-btn"
                                  data-size="sm"
                                  data-variant="ghost"
                                  disabled={isBusy}
                                  onclick={() => insertReplySuggestion(line.text)}
                                >
                                  <Code2 size={12} />
                                  <span>Suggest change</span>
                                </button>
                                <div class="flex items-center gap-1.5">
                                  <button type="button" class="gp-btn" data-size="sm" data-variant="ghost" disabled={isBusy} onclick={() => (replyingThreadId = null)}>Cancel</button>
                                  <button type="button" class="gp-btn" data-size="sm" data-variant="primary" disabled={isBusy || !replyDraft.trim()} data-testid="unified-thread-reply-submit" onclick={() => void submitThreadReply(thread.id)}>Post reply</button>
                                </div>
                              </div>
                            </div>
                          {/if}
                        </div>
                      {/each}
                      {#each lineComments as c (c.id)}
                        <div class="mx-4 my-1 flex items-start justify-between gap-2 rounded-lg border border-accent/35 bg-accent/10 px-2.5 py-2 font-sans text-micro text-textPrimary" data-testid="unified-inline-comment">
                          <div class="min-w-0 flex-1 space-y-1">
                            <span class="font-mono text-accent">Draft · {c.filePath}:{c.startLine}{c.endLine > c.startLine ? `-${c.endLine}` : ""}</span>
                            {#each parseSuggestionBlocks(c.note) as part, partIdx (partIdx)}
                              {#if part.kind === "suggestion"}
                                <div class="rounded border border-ok/35 bg-ok/10 overflow-hidden" data-testid="review-suggestion-block">
                                  <div class="bg-ok/15 px-2 py-0.5 font-mono text-ok">Suggested change</div>
                                  <pre class="overflow-x-auto px-2 py-1 font-mono text-textPrimary">{part.code}</pre>
                                </div>
                              {:else}
                                <p class="whitespace-pre-wrap break-words">{part.text}</p>
                              {/if}
                            {/each}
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
                            placeholder="Write review comment or code suggestion…"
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
                          <div class="flex items-center justify-between gap-2">
                            <button
                              type="button"
                              class="gp-btn"
                              data-size="sm"
                              data-variant="ghost"
                              data-testid="unified-comment-suggest-btn"
                              onclick={insertDraftSuggestion}
                            >
                              <Code2 size={12} />
                              <span>Suggest change</span>
                            </button>
                            <div class="flex items-center gap-1.5">
                              <button type="button" class="gp-btn" data-size="sm" data-variant="ghost" onclick={() => (draftAnchor = null)}>Cancel</button>
                              <button type="button" class="gp-btn" data-size="sm" data-variant="primary" disabled={!draftNote.trim()} onclick={submitDraftComment}>Add comment</button>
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
