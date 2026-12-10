<script lang="ts">
  import { tick } from "svelte";
  import { ChevronDown, ChevronRight, FileDiff, Filter, MessageSquarePlus, Pencil, Trash2 } from "@lucide/svelte";
  import {
    buildUnifiedRangeAnchor,
    splitUnifiedPatch,
    type UnifiedFileStatus,
    type UnifiedLinePosition,
    type UnifiedPatchFile,
  } from "../diff/unifiedPatch";
  import type { AddReviewCommentInput, ReviewComment, ReviewCommentSide } from "../diff/reviewComments";

  interface Props {
    patch: string;
    truncated?: boolean;
    redacted?: boolean;
    totalBytes?: number;
    emptyMessage?: string;
    defaultExpandLimit?: number;
    comments?: readonly ReviewComment[];
    onAddComment?: (input: Omit<AddReviewCommentInput, "scopeKey">) => void;
    onUpdateComment?: (id: string, note: string) => void;
    onRemoveComment?: (id: string) => void;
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
    onUpdateComment,
    onRemoveComment,
  }: Props = $props();

  let rootEl = $state<HTMLElement>();

  let draftAnchor = $state<{
    fileKey: string;
    filePath: string;
    startLine: number;
    endLine: number;
    side: ReviewCommentSide;
    snippet: string;
    startPos: UnifiedLinePosition;
    endPos: UnifiedLinePosition;
    rowKey: string;
  } | null>(null);
  let draftNote = $state("");
  let lastClickedLine = $state<{
    fileKey: string;
    pos: UnifiedLinePosition;
  } | null>(null);

  let editingCommentId = $state<string | null>(null);
  let editingCommentNote = $state("");
  let highlightedRowKey = $state<string | null>(null);
  let highlightTimer: ReturnType<typeof setTimeout> | null = null;

  function openLineAnchor(
    file: UnifiedPatchFile,
    fileKey: string,
    hunkIdx: number,
    lineIdx: number,
    shiftKey: boolean,
  ) {
    if (!onAddComment) return;
    const currentPos: UnifiedLinePosition = { hunkIdx, lineIdx };
    const fromPos =
      shiftKey && lastClickedLine?.fileKey === fileKey
        ? lastClickedLine.pos
        : currentPos;
    const anchor = buildUnifiedRangeAnchor(file, fromPos, currentPos);
    if (!anchor) return;
    if (!shiftKey || lastClickedLine?.fileKey !== fileKey) {
      lastClickedLine = { fileKey, pos: currentPos };
    }
    draftAnchor = {
      fileKey,
      filePath: anchor.filePath,
      startLine: anchor.startLine,
      endLine: anchor.endLine,
      side: anchor.side,
      snippet: anchor.snippet,
      startPos: anchor.startPos,
      endPos: anchor.endPos,
      rowKey: `${fileKey}:${anchor.endPos.hunkIdx}:${anchor.endPos.lineIdx}`,
    };
    draftNote = "";
  }

  function isInDraftRange(fileKey: string, hunkIdx: number, lineIdx: number): boolean {
    if (!draftAnchor || draftAnchor.fileKey !== fileKey) return false;
    const { startPos, endPos } = draftAnchor;
    if (hunkIdx < startPos.hunkIdx || hunkIdx > endPos.hunkIdx) return false;
    if (hunkIdx === startPos.hunkIdx && lineIdx < startPos.lineIdx) return false;
    if (hunkIdx === endPos.hunkIdx && lineIdx > endPos.lineIdx) return false;
    return true;
  }

  function submitDraftComment() {
    if (!draftAnchor || !onAddComment || !draftNote.trim()) return;
    onAddComment({
      filePath: draftAnchor.filePath,
      startLine: draftAnchor.startLine,
      endLine: draftAnchor.endLine,
      side: draftAnchor.side,
      snippet: draftAnchor.snippet,
      note: draftNote.trim(),
    });
    draftAnchor = null;
    draftNote = "";
  }

  function startInlineEdit(comment: ReviewComment) {
    editingCommentId = comment.id;
    editingCommentNote = comment.note;
  }

  function cancelInlineEdit() {
    editingCommentId = null;
    editingCommentNote = "";
  }

  function saveInlineEdit() {
    if (!editingCommentId || !onUpdateComment) return;
    const trimmed = editingCommentNote.trim();
    if (!trimmed) return;
    onUpdateComment(editingCommentId, trimmed);
    editingCommentId = null;
    editingCommentNote = "";
  }

  function commentsAnchoredAtLine(filePath: string, lineNumber: number, side: ReviewCommentSide): ReviewComment[] {
    return comments.filter(
      (c) => c.filePath === filePath && c.side === side && lineNumber === c.endLine,
    );
  }

  function lineHasCommentRange(filePath: string, lineNumber: number, side: ReviewCommentSide): boolean {
    return comments.some(
      (c) => c.filePath === filePath && c.side === side && lineNumber >= c.startLine && lineNumber <= c.endLine,
    );
  }

  function fileCommentCount(filePath: string): number {
    return comments.filter((c) => c.filePath === filePath).length;
  }

  /**
   * Expands the target file (and line limit if needed) and scrolls the anchored
   * diff row into view. Used by `PullRequestDetail` when clicking a comment in
   * `ReviewCommentsDrawer`.
   */
  export async function jumpToComment(
    comment: Pick<ReviewComment, "filePath" | "startLine" | "side">,
  ): Promise<void> {
    const fileIdx = files.findIndex((f) => f.path === comment.filePath);
    if (fileIdx < 0) return;
    const file = files[fileIdx];
    const key = `${fileIdx}:${file.path}`;

    if (fileFilter.trim() && !file.path.toLowerCase().includes(fileFilter.trim().toLowerCase())) {
      fileFilter = "";
    }
    expandedMap = { ...expandedMap, [key]: true };

    let targetRowKey: string | null = null;
    let fallbackRowKey: string | null = null;
    let targetFlatIdx = 0;
    let flatIdx = 0;

    for (let h = 0; h < file.hunks.length; h += 1) {
      const hunk = file.hunks[h];
      for (let l = 0; l < hunk.lines.length; l += 1) {
        const line = hunk.lines[l];
        const side: ReviewCommentSide =
          line.kind === "del" ? "old" : line.kind === "add" ? "new" : "ctx";
        const lineNum = side === "old" ? (line.oldLine ?? 0) : (line.newLine ?? line.oldLine ?? 0);
        if (lineNum === comment.startLine) {
          const candidateKey = `${key}:${h}:${l}`;
          if (side === comment.side) {
            targetRowKey = candidateKey;
            targetFlatIdx = flatIdx;
            break;
          }
          if (!fallbackRowKey) {
            fallbackRowKey = candidateKey;
            targetFlatIdx = flatIdx;
          }
        }
        flatIdx += 1;
      }
      if (targetRowKey) break;
    }

    const chosenRowKey = targetRowKey ?? fallbackRowKey;
    if (chosenRowKey) {
      const currentLimit = lineLimits[key] ?? MAX_LINES_PER_FILE;
      if (targetFlatIdx >= currentLimit) {
        lineLimits = {
          ...lineLimits,
          [key]: Math.min(MAX_RENDERED_LINES_PER_FILE, targetFlatIdx + 50),
        };
      }
    }

    await tick();
    const container = rootEl;
    if (!container) return;

    const targetEl = chosenRowKey
      ? container.querySelector<HTMLElement>(`[data-patch-row-key="${CSS.escape(chosenRowKey)}"]`)
      : null;
    const fileEl = container.querySelector<HTMLElement>(`[data-patch-file-key="${CSS.escape(key)}"]`);
    const scrollTarget = targetEl ?? fileEl;
    scrollTarget?.scrollIntoView({ behavior: "smooth", block: "center" });

    if (chosenRowKey) {
      highlightedRowKey = chosenRowKey;
      if (highlightTimer) clearTimeout(highlightTimer);
      highlightTimer = setTimeout(() => {
        highlightedRowKey = null;
        highlightTimer = null;
      }, 2200);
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
        <div class="rounded border border-border bg-background overflow-hidden" data-patch-file-key={key}>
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
                      {@const lineComments = lineNum > 0 ? commentsAnchoredAtLine(file.path, lineNum, side) : []}
                      {@const inDraftRange = isInDraftRange(key, hunkIdx, lineIdx)}
                      {@const inSavedRange = lineNum > 0 && lineHasCommentRange(file.path, lineNum, side)}
                      {@const isJumped = highlightedRowKey === rowKey}
                      <div
                        data-patch-row-key={rowKey}
                        class="group flex items-stretch whitespace-pre {isJumped
                          ? 'bg-accent/20 text-text'
                          : inDraftRange
                            ? 'bg-accent/15 text-text'
                            : line.kind === 'add'
                              ? 'bg-ok/10 text-text'
                              : line.kind === 'del'
                                ? 'bg-danger/10 text-text'
                                : line.kind === 'meta'
                                  ? 'text-textMuted italic'
                                  : inSavedRange
                                    ? 'bg-accent/5 text-text'
                                    : 'text-textMuted'}"
                      >
                        {#if onAddComment && lineNum > 0 && line.kind !== "meta"}
                          <button
                            type="button"
                            class="w-5 shrink-0 flex items-center justify-center opacity-0 group-hover:opacity-100 focus:opacity-100 text-accent hover:bg-accent/15"
                            aria-label={`Comment on ${file.path}:${lineNum}`}
                            title={`Click to comment on ${file.path}:${lineNum} (Shift-click to select range)`}
                            data-testid="unified-line-comment-btn"
                            onclick={(e) => openLineAnchor(file, key, hunkIdx, lineIdx, e.shiftKey)}
                          >
                            <MessageSquarePlus size={11} />
                          </button>
                        {/if}
                        {#if onAddComment && lineNum > 0 && line.kind !== "meta"}
                          <button
                            type="button"
                            class="w-10 shrink-0 px-1.5 text-right select-none opacity-60 hover:opacity-100 tabular-nums"
                            tabindex={-1}
                            title={`Select ${file.path}:${lineNum} (Shift-click for multi-line range)`}
                            onclick={(e) => openLineAnchor(file, key, hunkIdx, lineIdx, e.shiftKey)}
                          >
                            {line.oldLine ?? ""}
                          </button>
                          <button
                            type="button"
                            class="w-10 shrink-0 pr-2 pl-1.5 text-right select-none opacity-60 hover:opacity-100 tabular-nums"
                            tabindex={-1}
                            title={`Select ${file.path}:${lineNum} (Shift-click for multi-line range)`}
                            onclick={(e) => openLineAnchor(file, key, hunkIdx, lineIdx, e.shiftKey)}
                          >
                            {line.newLine ?? ""}
                          </button>
                        {:else}
                          <span class="w-10 shrink-0 px-1.5 text-right select-none opacity-60 tabular-nums">{line.oldLine ?? ""}</span>
                          <span class="w-10 shrink-0 pr-2 pl-1.5 text-right select-none opacity-60 tabular-nums">{line.newLine ?? ""}</span>
                        {/if}
                        <span class="w-5 shrink-0 text-center select-none">{line.kind === "add" ? "+" : line.kind === "del" ? "-" : line.kind === "meta" ? "\\" : " "}</span>
                        <span class="px-1.5 flex-1">{line.text}</span>
                      </div>
                      {#each lineComments as c (c.id)}
                        {@const isEditingInline = editingCommentId === c.id}
                        <div class="mx-4 my-1 flex items-start justify-between gap-2 rounded border border-accent/35 bg-accent/10 px-2.5 py-1.5 font-sans text-micro text-textPrimary" data-testid="unified-inline-comment">
                          <div class="min-w-0 flex-1 space-y-1">
                            <span class="font-mono text-accent">{c.filePath}:{c.startLine}{c.endLine > c.startLine ? `-${c.endLine}` : ""}</span>
                            {#if isEditingInline}
                              <div class="space-y-1.5" data-testid="unified-inline-editor">
                                <textarea
                                  class="gp-field-multi w-full min-h-12 text-xs"
                                  aria-label={`Edit review note for ${c.filePath}:${c.startLine}`}
                                  bind:value={editingCommentNote}
                                  onkeydown={(e) => {
                                    if ((e.metaKey || e.ctrlKey) && e.key === "Enter") {
                                      e.preventDefault();
                                      saveInlineEdit();
                                    } else if (e.key === "Escape") {
                                      e.preventDefault();
                                      cancelInlineEdit();
                                    }
                                  }}
                                ></textarea>
                                <div class="flex items-center justify-end gap-1.5">
                                  <button type="button" class="gp-btn" data-size="sm" data-variant="ghost" onclick={cancelInlineEdit}>Cancel</button>
                                  <button type="button" class="gp-btn" data-size="sm" data-variant="primary" disabled={!editingCommentNote.trim()} onclick={saveInlineEdit}>Save</button>
                                </div>
                              </div>
                            {:else}
                              <p class="whitespace-pre-wrap break-words">{c.note}</p>
                            {/if}
                          </div>
                          <div class="flex items-center gap-1 shrink-0">
                            {#if onUpdateComment}
                              <button
                                type="button"
                                class="gp-icon-btn text-textMuted hover:text-accent shrink-0"
                                data-size="sm"
                                aria-label="Edit review comment"
                                data-testid="unified-inline-edit-btn"
                                onclick={() => (isEditingInline ? cancelInlineEdit() : startInlineEdit(c))}
                              >
                                <Pencil size={11} />
                              </button>
                            {/if}
                            {#if onRemoveComment}
                              <button
                                type="button"
                                class="gp-icon-btn text-textMuted hover:text-danger shrink-0"
                                data-size="sm"
                                aria-label="Remove review comment"
                                onclick={() => {
                                  if (editingCommentId === c.id) cancelInlineEdit();
                                  onRemoveComment?.(c.id);
                                }}
                              >
                                <Trash2 size={11} />
                              </button>
                            {/if}
                          </div>
                        </div>
                      {/each}
                      {#if draftAnchor?.rowKey === rowKey}
                        <div class="mx-4 my-1 rounded border border-accent/35 bg-surface p-2 font-sans space-y-1.5" data-testid="unified-comment-composer">
                          <div class="flex items-center justify-between gap-2 text-micro font-mono text-textMuted">
                            <span>
                              Comment on {draftAnchor.filePath}:{draftAnchor.startLine}{draftAnchor.endLine > draftAnchor.startLine ? `-${draftAnchor.endLine}` : ""}
                            </span>
                            {#if draftAnchor.startLine === draftAnchor.endLine}
                              <span class="font-sans text-textMuted">Shift-click another line for a range</span>
                            {/if}
                          </div>
                          <textarea
                            class="gp-field-multi w-full min-h-12 text-xs"
                            placeholder="Write review note for the agent…"
                            aria-label={`Review note for ${draftAnchor.filePath}:${draftAnchor.startLine}${draftAnchor.endLine > draftAnchor.startLine ? `-${draftAnchor.endLine}` : ""}`}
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
