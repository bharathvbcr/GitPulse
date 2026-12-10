<script lang="ts">
  import {
    Check,
    ChevronDown,
    ChevronRight,
    Cloud,
    FileDiff,
    Filter,
    MessageSquarePlus,
    Pencil,
    RotateCcw,
    Trash2,
  } from "@lucide/svelte";
  import { tick } from "svelte";
  import { splitUnifiedPatch, type UnifiedFileStatus } from "../diff/unifiedPatch";
  import type { AddReviewCommentInput, ReviewComment, ReviewCommentSide } from "../diff/reviewComments";
  import type { PendingReviewDraft, ReviewThread } from "../github/types";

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
    reviewThreads?: readonly ReviewThread[];
    pendingDrafts?: readonly PendingReviewDraft[];
    focusedAnchorId?: string | null;
    composerMode?: "github" | "agent";
    onComposerModeChange?: (mode: "github" | "agent") => void;
    onAddGitHubDraft?: (input: {
      path: string;
      line: number;
      side: "LEFT" | "RIGHT";
      body: string;
    }) => Promise<boolean>;
    onUpdateGitHubDraft?: (commentId: string, body: string) => Promise<boolean>;
    onDeleteGitHubDraft?: (commentId: string) => Promise<boolean>;
    onReplyToThread?: (threadId: string, body: string) => Promise<boolean>;
    onToggleResolveThread?: (threadId: string, resolve: boolean) => Promise<boolean>;
    syncBusy?: boolean;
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
    reviewThreads = [],
    pendingDrafts = [],
    focusedAnchorId = null,
    composerMode,
    onComposerModeChange,
    onAddGitHubDraft,
    onUpdateGitHubDraft,
    onDeleteGitHubDraft,
    onReplyToThread,
    onToggleResolveThread,
    syncBusy = false,
  }: Props = $props();

  let draftAnchor = $state<{
    filePath: string;
    lineNumber: number;
    side: ReviewCommentSide;
    snippet: string;
    rowKey: string;
  } | null>(null);
  let draftNote = $state("");
  let submittingDraft = $state(false);
  let localComposerMode = $state<"github" | "agent">("github");
  let editingDraftId = $state<string | null>(null);
  let editingDraftBody = $state("");
  let replyDrafts = $state<Record<string, string>>({});
  let busyThreadId = $state<string | null>(null);

  const canCommentOnLine = $derived(Boolean(onAddComment || onAddGitHubDraft));
  const activeComposerMode = $derived<"github" | "agent">(
    onAddGitHubDraft && onAddComment
      ? (composerMode ?? localComposerMode)
      : onAddGitHubDraft
        ? "github"
        : "agent",
  );

  function setComposerMode(mode: "github" | "agent") {
    localComposerMode = mode;
    onComposerModeChange?.(mode);
  }

  async function submitDraftComment() {
    if (!draftAnchor || !draftNote.trim() || submittingDraft) return;
    if (activeComposerMode === "github" && onAddGitHubDraft) {
      submittingDraft = true;
      try {
        const ok = await onAddGitHubDraft({
          path: draftAnchor.filePath,
          line: draftAnchor.lineNumber,
          side: draftAnchor.side === "old" ? "LEFT" : "RIGHT",
          body: draftNote.trim(),
        });
        if (ok) {
          draftAnchor = null;
          draftNote = "";
        }
      } finally {
        submittingDraft = false;
      }
      return;
    }
    if (!onAddComment) return;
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

  function startEditingDraft(draft: PendingReviewDraft) {
    editingDraftId = draft.comment_id;
    editingDraftBody = draft.body;
  }

  async function saveEditingDraft(commentId: string) {
    if (!onUpdateGitHubDraft || !editingDraftBody.trim() || submittingDraft) return;
    submittingDraft = true;
    try {
      const ok = await onUpdateGitHubDraft(commentId, editingDraftBody.trim());
      if (ok) {
        editingDraftId = null;
        editingDraftBody = "";
      }
    } finally {
      submittingDraft = false;
    }
  }

  async function submitThreadReply(threadId: string) {
    if (!onReplyToThread || busyThreadId) return;
    const text = (replyDrafts[threadId] ?? "").trim();
    if (!text) return;
    busyThreadId = threadId;
    try {
      const ok = await onReplyToThread(threadId, text);
      if (ok) {
        replyDrafts = { ...replyDrafts, [threadId]: "" };
      }
    } finally {
      busyThreadId = null;
    }
  }

  async function toggleThreadResolve(thread: ReviewThread) {
    if (!onToggleResolveThread || busyThreadId) return;
    busyThreadId = thread.id;
    try {
      await onToggleResolveThread(thread.id, !thread.is_resolved);
    } finally {
      busyThreadId = null;
    }
  }

  function matchesSide(diffSide: string | undefined | null, lineSide: ReviewCommentSide): boolean {
    const isLeft = (diffSide ?? "RIGHT").toUpperCase() === "LEFT";
    return isLeft ? lineSide === "old" : lineSide !== "old";
  }

  function commentsForLine(filePath: string, lineNumber: number, side: ReviewCommentSide): ReviewComment[] {
    return comments.filter(
      (c) => c.filePath === filePath && c.side === side && lineNumber >= c.startLine && lineNumber <= c.endLine,
    );
  }

  function threadsForLine(filePath: string, lineNumber: number, side: ReviewCommentSide): ReviewThread[] {
    return reviewThreads.filter((t) => {
      if (t.path !== filePath || !matchesSide(t.diff_side, side)) return false;
      const targetLine = t.line ?? t.original_line;
      return targetLine === lineNumber;
    });
  }

  function draftsForLine(filePath: string, lineNumber: number, side: ReviewCommentSide): PendingReviewDraft[] {
    return pendingDrafts.filter((d) => {
      if (d.path !== filePath || !matchesSide(d.diff_side, side)) return false;
      return d.line === lineNumber;
    });
  }

  function unanchoredThreadsForFile(filePath: string, renderedLines: Set<string>): ReviewThread[] {
    return reviewThreads.filter((t) => {
      if (t.path !== filePath) return false;
      const targetLine = t.line ?? t.original_line;
      if (!targetLine) return true;
      const sideKey = (t.diff_side ?? "RIGHT").toUpperCase() === "LEFT" ? "old" : "new";
      return !renderedLines.has(`${sideKey}:${targetLine}`);
    });
  }

  function unanchoredDraftsForFile(filePath: string, renderedLines: Set<string>): PendingReviewDraft[] {
    return pendingDrafts.filter((d) => {
      if (d.path !== filePath) return false;
      if (!d.line) return true;
      const sideKey = (d.diff_side ?? "RIGHT").toUpperCase() === "LEFT" ? "old" : "new";
      return !renderedLines.has(`${sideKey}:${d.line}`);
    });
  }

  function fileCommentCount(filePath: string): number {
    return comments.filter((c) => c.filePath === filePath).length;
  }

  function fileThreadCount(filePath: string): number {
    return (
      reviewThreads.filter((t) => t.path === filePath).length +
      pendingDrafts.filter((d) => d.path === filePath).length
    );
  }

  function shortTimestamp(iso: string): string {
    if (!iso) return "";
    const parsed = Date.parse(iso);
    if (Number.isNaN(parsed)) return iso;
    const diffMins = Math.max(0, Math.round((Date.now() - parsed) / 60_000));
    if (diffMins < 1) return "just now";
    if (diffMins < 60) return `${diffMins}m ago`;
    const diffHours = Math.round(diffMins / 60);
    if (diffHours < 24) return `${diffHours}h ago`;
    const diffDays = Math.round(diffHours / 24);
    return `${diffDays}d ago`;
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
      const path = files[i].path;
      const hasConversation = fileThreadCount(path) > 0;
      initial[`${i}:${path}`] = expandAll || i < 2 || hasConversation;
    }
    expandedMap = initial;
    lineLimits = {};
    fileFilter = "";
  });

  $effect(() => {
    const targetId = focusedAnchorId;
    if (!targetId) return;
    let targetPath: string | null = null;
    if (targetId.startsWith("review-thread-")) {
      const id = targetId.slice("review-thread-".length);
      targetPath = reviewThreads.find((t) => t.id === id)?.path ?? null;
    } else if (targetId.startsWith("review-draft-")) {
      const id = targetId.slice("review-draft-".length);
      targetPath = pendingDrafts.find((d) => d.comment_id === id)?.path ?? null;
    } else if (targetId.startsWith("review-file-")) {
      targetPath = targetId.slice("review-file-".length);
    }
    if (targetPath) {
      const matchIdx = files.findIndex((f) => f.path === targetPath);
      if (matchIdx >= 0) {
        const key = `${matchIdx}:${files[matchIdx].path}`;
        if (!isExpanded(key)) {
          expandedMap = { ...expandedMap, [key]: true };
        }
      }
    }
    if (typeof document !== "undefined") {
      void tick().then(() => {
        const el = document.getElementById(targetId);
        if (el && typeof el.scrollIntoView === "function") {
          el.scrollIntoView({ behavior: "smooth", block: "center" });
        }
      });
    }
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
      {#snippet githubThreadCard(thread: ReviewThread)}
        {@const anchorId = `review-thread-${thread.id}`}
        {@const isFocused = focusedAnchorId === anchorId}
        {@const firstComment = thread.comments[0]}
        {@const threadBusy = syncBusy || busyThreadId === thread.id}
        <div
          id={anchorId}
          class="mx-4 my-1.5 rounded border {isFocused ? 'border-accent/90' : 'border-border'} bg-surface overflow-hidden font-sans text-micro text-textPrimary"
          data-testid="unified-github-thread"
          data-thread-id={thread.id}
          data-resolved={thread.is_resolved ? "true" : "false"}
        >
          <div class="flex flex-wrap items-center justify-between gap-2 bg-background/80 px-2.5 py-1.5">
            <div class="flex flex-wrap items-center gap-1.5 min-w-0">
              <span class="font-medium text-textPrimary">{firstComment?.author || "reviewer"}</span>
              {#if firstComment?.created_at}
                <span class="text-textMuted">{shortTimestamp(firstComment.created_at)}</span>
              {/if}
              {#if thread.is_resolved}
                <span class="gp-chip" data-tone="ok">Resolved</span>
              {:else}
                <span class="gp-chip" data-tone="danger">Unresolved</span>
              {/if}
              {#if thread.is_outdated}
                <span class="gp-chip" data-tone="neutral">Outdated</span>
              {/if}
            </div>
            {#if onToggleResolveThread}
              <button
                type="button"
                class="gp-btn shrink-0"
                data-size="sm"
                disabled={threadBusy}
                data-testid="unified-thread-resolve-btn"
                onclick={() => void toggleThreadResolve(thread)}
              >
                {#if thread.is_resolved}
                  <RotateCcw size={11} />
                  <span>Reopen thread</span>
                {:else}
                  <Check size={11} />
                  <span>Resolve thread</span>
                {/if}
              </button>
            {/if}
          </div>
          <div class="space-y-2 px-2.5 py-2">
            {#each thread.comments as comment, idx (comment.id)}
              <div class={idx > 0 ? "pt-1.5 space-y-0.5" : "space-y-0.5"}>
                {#if idx > 0}
                  <div class="flex items-center gap-1.5 text-textMuted">
                    <span class="font-medium text-textPrimary">{comment.author}</span>
                    {#if comment.created_at}
                      <span>{shortTimestamp(comment.created_at)}</span>
                    {/if}
                    {#if comment.is_pending}
                      <span class="gp-chip" data-tone="warn">Pending</span>
                    {/if}
                  </div>
                {/if}
                <p class="whitespace-pre-wrap break-words text-textPrimary/90">{comment.body}</p>
              </div>
            {/each}
          </div>
          {#if onReplyToThread}
            <div class="flex items-center gap-1.5 px-2.5 pb-2">
              <input
                type="text"
                class="gp-field flex-1 min-w-0 text-micro"
                placeholder={`Reply to ${firstComment?.author || "thread"}…`}
                aria-label={`Reply to thread on ${thread.path}`}
                value={replyDrafts[thread.id] ?? ""}
                disabled={threadBusy}
                oninput={(e) => {
                  replyDrafts = { ...replyDrafts, [thread.id]: (e.currentTarget as HTMLInputElement).value };
                }}
                onkeydown={(e) => {
                  if (e.key === "Enter" && !e.shiftKey) {
                    e.preventDefault();
                    void submitThreadReply(thread.id);
                  }
                }}
              />
              <button
                type="button"
                class="gp-btn shrink-0"
                data-size="sm"
                disabled={threadBusy || !(replyDrafts[thread.id] ?? "").trim()}
                data-testid="unified-thread-reply-btn"
                onclick={() => void submitThreadReply(thread.id)}
              >
                Reply
              </button>
            </div>
          {/if}
        </div>
      {/snippet}

      {#snippet pendingDraftCard(draft: PendingReviewDraft)}
        {@const anchorId = `review-draft-${draft.comment_id}`}
        {@const isFocused = focusedAnchorId === anchorId}
        {@const isEditing = editingDraftId === draft.comment_id}
        {@const isOptimistic = draft.comment_id.startsWith("optimistic-")}
        <div
          id={anchorId}
          class="mx-4 my-1.5 rounded border {isFocused ? 'border-warn/90' : 'border-warn/35'} bg-warn/10 overflow-hidden font-sans text-micro text-textPrimary"
          data-testid="unified-pending-draft"
          data-draft-id={draft.comment_id}
        >
          <div class="flex flex-wrap items-center justify-between gap-2 bg-warn/10 px-2.5 py-1.5">
            <div class="flex items-center gap-1.5">
              <span class="gp-chip" data-tone="warn">Pending</span>
              <span class="inline-flex items-center gap-1 text-textMuted">
                <Cloud size={11} />
                <span>{isOptimistic ? "Syncing with GitHub…" : "Synced with github.com"}</span>
              </span>
            </div>
            {#if !isOptimistic && (onUpdateGitHubDraft || onDeleteGitHubDraft)}
              <div class="flex items-center gap-1">
                {#if onUpdateGitHubDraft && !isEditing}
                  <button
                    type="button"
                    class="gp-btn"
                    data-size="sm"
                    disabled={syncBusy || submittingDraft}
                    data-testid="unified-pending-draft-edit-btn"
                    onclick={() => startEditingDraft(draft)}
                  >
                    <Pencil size={11} />
                    <span>Edit</span>
                  </button>
                {/if}
                {#if onDeleteGitHubDraft}
                  <button
                    type="button"
                    class="gp-btn"
                    data-variant="danger"
                    data-size="sm"
                    disabled={syncBusy || submittingDraft}
                    data-testid="unified-pending-draft-delete-btn"
                    onclick={() => void onDeleteGitHubDraft?.(draft.comment_id)}
                  >
                    <Trash2 size={11} />
                    <span>Delete</span>
                  </button>
                {/if}
              </div>
            {/if}
          </div>
          <div class="px-2.5 py-2">
            {#if isEditing}
              <div class="space-y-1.5">
                <textarea
                  class="gp-field-multi w-full min-h-12 text-xs"
                  aria-label={`Edit pending draft on ${draft.path}`}
                  bind:value={editingDraftBody}
                  disabled={syncBusy || submittingDraft}
                  onkeydown={(e) => {
                    if ((e.metaKey || e.ctrlKey) && e.key === "Enter") {
                      e.preventDefault();
                      void saveEditingDraft(draft.comment_id);
                    } else if (e.key === "Escape") {
                      e.preventDefault();
                      editingDraftId = null;
                    }
                  }}
                ></textarea>
                <div class="flex items-center justify-end gap-1.5">
                  <button
                    type="button"
                    class="gp-btn"
                    data-size="sm"
                    data-variant="ghost"
                    onclick={() => (editingDraftId = null)}
                  >
                    Cancel
                  </button>
                  <button
                    type="button"
                    class="gp-btn"
                    data-size="sm"
                    data-variant="primary"
                    disabled={syncBusy || submittingDraft || !editingDraftBody.trim()}
                    onclick={() => void saveEditingDraft(draft.comment_id)}
                  >
                    Save draft
                  </button>
                </div>
              </div>
            {:else}
              <p class="whitespace-pre-wrap break-words text-textPrimary">{draft.body}</p>
            {/if}
          </div>
        </div>
      {/snippet}

      {#each indexedFiles as { file, key } (key)}
        {@const open = isExpanded(key)}
        {@const threadCount = fileThreadCount(file.path)}
        <div id={`review-file-${file.path}`} class="rounded border border-border bg-background overflow-hidden">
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
              {#if threadCount > 0}
                <span class="gp-chip" data-tone="warn" data-testid="unified-file-thread-count">
                  {threadCount} {threadCount === 1 ? "thread" : "threads"}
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
              {@const renderedLineKeys = new Set(
                file.hunks.flatMap((h) =>
                  h.lines.map((l) => {
                    const s = l.kind === "del" ? "old" : "new";
                    const n = s === "old" ? (l.oldLine ?? 0) : (l.newLine ?? l.oldLine ?? 0);
                    return `${s}:${n}`;
                  }),
                ),
              )}
              {@const fileUnanchoredThreads = unanchoredThreadsForFile(file.path, renderedLineKeys)}
              {@const fileUnanchoredDrafts = unanchoredDraftsForFile(file.path, renderedLineKeys)}
              {#if fileUnanchoredThreads.length > 0 || fileUnanchoredDrafts.length > 0}
                <div class="py-1 space-y-1">
                  {#each fileUnanchoredThreads as thread (thread.id)}
                    {@render githubThreadCard(thread)}
                  {/each}
                  {#each fileUnanchoredDrafts as draft (draft.comment_id)}
                    {@render pendingDraftCard(draft)}
                  {/each}
                </div>
              {/if}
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
                      {@const lineDrafts = lineNum > 0 ? draftsForLine(file.path, lineNum, side) : []}
                      <div
                        class="group flex items-stretch whitespace-pre {line.kind === 'add'
                          ? 'bg-ok/10 text-text'
                          : line.kind === 'del'
                            ? 'bg-danger/10 text-text'
                            : line.kind === 'meta'
                              ? 'text-textMuted italic'
                              : 'text-textMuted'}"
                      >
                        {#if canCommentOnLine && lineNum > 0 && line.kind !== "meta"}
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
                        {@render githubThreadCard(thread)}
                      {/each}
                      {#each lineDrafts as draft (draft.comment_id)}
                        {@render pendingDraftCard(draft)}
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
                          <div class="flex flex-wrap items-center justify-between gap-2">
                            <div class="text-micro font-mono text-textMuted">
                              Comment on {draftAnchor.filePath}:{draftAnchor.lineNumber}
                            </div>
                            {#if onAddGitHubDraft && onAddComment}
                              <div class="gp-segmented inline-flex p-0.5!" role="group" aria-label="Inline comment destination" data-testid="unified-composer-mode-toggle">
                                <button
                                  type="button"
                                  class="gp-seg-btn px-2! text-micro"
                                  data-active={activeComposerMode === "github" ? "true" : "false"}
                                  onclick={() => setComposerMode("github")}
                                >
                                  GitHub draft
                                </button>
                                <button
                                  type="button"
                                  class="gp-seg-btn px-2! text-micro"
                                  data-active={activeComposerMode === "agent" ? "true" : "false"}
                                  onclick={() => setComposerMode("agent")}
                                >
                                  Send to agent
                                </button>
                              </div>
                            {/if}
                          </div>
                          <textarea
                            class="gp-field-multi w-full min-h-12 text-xs"
                            placeholder={activeComposerMode === "github"
                              ? "Write pending GitHub review draft…"
                              : "Write review note for the agent…"}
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
                          <div class="flex items-center justify-end gap-1.5">
                            <button type="button" class="gp-btn" data-size="sm" data-variant="ghost" onclick={() => (draftAnchor = null)}>Cancel</button>
                            <button
                              type="button"
                              class="gp-btn"
                              data-size="sm"
                              data-variant="primary"
                              disabled={!draftNote.trim() || submittingDraft}
                              onclick={() => void submitDraftComment()}
                            >
                              {activeComposerMode === "github"
                                ? submittingDraft
                                  ? "Syncing…"
                                  : "Add pending draft"
                                : "Add comment"}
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
