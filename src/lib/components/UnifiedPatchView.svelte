<script lang="ts">
  import { tick } from "svelte";
  import { ChevronDown, ChevronRight, FileDiff, Filter, MessageSquarePlus, Trash2 } from "@lucide/svelte";
  import { splitUnifiedPatch, type UnifiedFileStatus } from "../diff/unifiedPatch";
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

  interface LineCursor {
    fileKey: string;
    filePath: string;
    hunkIdx: number;
    lineIdx: number;
    lineNumber: number;
    side: ReviewCommentSide;
  }

  let rootEl = $state<HTMLDivElement>();
  let lastCursor = $state<LineCursor | null>(null);
  let draftAnchor = $state<{
    fileKey: string;
    filePath: string;
    startLine: number;
    endLine: number;
    side: ReviewCommentSide;
    snippet: string;
    rowKey: string;
  } | null>(null);
  let draftNote = $state("");

  let editingCommentId = $state<string | null>(null);
  let editingCommentNote = $state("");

  let highlightedAnchor = $state<{
    filePath: string;
    startLine: number;
    endLine: number;
    side?: ReviewCommentSide;
  } | null>(null);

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
    lastCursor = null;
  }

  function startInlineEdit(comment: ReviewComment) {
    editingCommentId = comment.id;
    editingCommentNote = comment.note;
  }

  function cancelInlineEdit() {
    editingCommentId = null;
    editingCommentNote = "";
  }

  function saveInlineEdit(id: string) {
    const trimmed = editingCommentNote.trim();
    if (!trimmed || !onUpdateComment) return;
    onUpdateComment(id, trimmed);
    editingCommentId = null;
    editingCommentNote = "";
  }

  function commentsAnchoredAtLine(
    filePath: string,
    lineNumber: number,
    side: ReviewCommentSide,
  ): ReviewComment[] {
    return comments.filter(
      (c) => c.filePath === filePath && c.side === side && lineNumber === c.endLine,
    );
  }

  function isLineInCommentOrHighlight(
    filePath: string,
    lineNumber: number,
    side: ReviewCommentSide,
  ): boolean {
    if (
      highlightedAnchor &&
      highlightedAnchor.filePath === filePath &&
      (!highlightedAnchor.side || highlightedAnchor.side === side) &&
      lineNumber >= highlightedAnchor.startLine &&
      lineNumber <= highlightedAnchor.endLine
    ) {
      return true;
    }
    if (
      draftAnchor &&
      draftAnchor.filePath === filePath &&
      draftAnchor.side === side &&
      lineNumber >= draftAnchor.startLine &&
      lineNumber <= draftAnchor.endLine
    ) {
      return true;
    }
    return false;
  }

  function fileCommentCount(filePath: string): number {
    return comments.filter((c) => c.filePath === filePath).length;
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

  function handleLineCommentClick(
    event: MouseEvent,
    fileKey: string,
    file: (typeof files)[number],
    hunkIdx: number,
    lineIdx: number,
    lineNum: number,
    side: ReviewCommentSide,
    rowKey: string,
    linePrefix: string,
    lineText: string,
  ) {
    if (event.shiftKey && lastCursor && lastCursor.fileKey === fileKey) {
      const startPos =
        lastCursor.hunkIdx < hunkIdx ||
        (lastCursor.hunkIdx === hunkIdx && lastCursor.lineIdx <= lineIdx)
          ? lastCursor
          : { fileKey, filePath: file.path, hunkIdx, lineIdx, lineNumber: lineNum, side };
      const endPos =
        startPos === lastCursor
          ? { fileKey, filePath: file.path, hunkIdx, lineIdx, lineNumber: lineNum, side }
          : lastCursor;

      const collected: { lineNum: number; text: string; rowKey: string }[] = [];
      for (let h = startPos.hunkIdx; h <= endPos.hunkIdx; h += 1) {
        const hunk = file.hunks[h];
        if (!hunk) continue;
        const lStart = h === startPos.hunkIdx ? startPos.lineIdx : 0;
        const lEnd = h === endPos.hunkIdx ? endPos.lineIdx : hunk.lines.length - 1;
        for (let l = lStart; l <= lEnd; l += 1) {
          const item = hunk.lines[l];
          if (!item || item.kind === "meta") continue;
          const itemSide: ReviewCommentSide =
            item.kind === "del" ? "old" : item.kind === "add" ? "new" : "ctx";
          const itemNum =
            itemSide === "old" ? (item.oldLine ?? 0) : (item.newLine ?? item.oldLine ?? 0);
          if (itemNum <= 0) continue;
          const prefix = item.kind === "add" ? "+" : item.kind === "del" ? "-" : " ";
          collected.push({
            lineNum: itemNum,
            text: `${prefix} ${item.text}`,
            rowKey: `${fileKey}:${h}:${l}`,
          });
        }
      }

      if (collected.length > 0) {
        const nums = collected.map((c) => c.lineNum);
        const startLine = Math.min(...nums);
        const endLine = Math.max(...nums);
        draftAnchor = {
          fileKey,
          filePath: file.path,
          startLine,
          endLine,
          side: endPos.side,
          snippet: collected.map((c) => c.text).join("\n"),
          rowKey: collected[collected.length - 1].rowKey,
        };
        draftNote = "";
        return;
      }
    }

    lastCursor = { fileKey, filePath: file.path, hunkIdx, lineIdx, lineNumber: lineNum, side };
    draftAnchor = {
      fileKey,
      filePath: file.path,
      startLine: lineNum,
      endLine: lineNum,
      side,
      snippet: `${linePrefix} ${lineText}`,
      rowKey,
    };
    draftNote = "";
  }

  /** Expands the file containing `anchor`, ensures the line is rendered, and scrolls it into view. */
  export async function jumpToAnchor(anchor: {
    filePath: string;
    startLine: number;
    endLine?: number;
    side?: ReviewCommentSide;
  }): Promise<void> {
    const fileIndex = files.findIndex((f) => f.path === anchor.filePath);
    if (fileIndex === -1) return;
    const file = files[fileIndex];
    const key = `${fileIndex}:${file.path}`;

    if (
      fileFilter.trim() &&
      !file.path.toLowerCase().includes(fileFilter.trim().toLowerCase())
    ) {
      fileFilter = "";
    }

    expandedMap = { ...expandedMap, [key]: true };

    let targetFlatIdx = -1;
    let targetRowKey: string | null = null;
    let seen = 0;
    for (let h = 0; h < file.hunks.length; h += 1) {
      const hunk = file.hunks[h];
      for (let l = 0; l < hunk.lines.length; l += 1) {
        const item = hunk.lines[l];
        const itemSide: ReviewCommentSide =
          item.kind === "del" ? "old" : item.kind === "add" ? "new" : "ctx";
        const itemNum =
          itemSide === "old" ? (item.oldLine ?? 0) : (item.newLine ?? item.oldLine ?? 0);
        const matchesLine = itemNum === anchor.startLine;
        const matchesSide = !anchor.side || itemSide === anchor.side;
        if (matchesLine && matchesSide) {
          targetFlatIdx = seen;
          targetRowKey = `${key}:${h}:${l}`;
          break;
        }
        seen += 1;
      }
      if (targetRowKey) break;
    }

    if (targetFlatIdx >= 0) {
      const currentLimit = lineLimits[key] ?? MAX_LINES_PER_FILE;
      if (targetFlatIdx >= currentLimit) {
        lineLimits = {
          ...lineLimits,
          [key]: Math.min(MAX_RENDERED_LINES_PER_FILE, targetFlatIdx + 50),
        };
      }
    }

    highlightedAnchor = {
      filePath: anchor.filePath,
      startLine: anchor.startLine,
      endLine: anchor.endLine ?? anchor.startLine,
      side: anchor.side,
    };

    await tick();
    if (!rootEl) return;
    const rowEl = targetRowKey
      ? rootEl.querySelector<HTMLElement>(`[data-row-key="${CSS.escape(targetRowKey)}"]`)
      : rootEl.querySelector<HTMLElement>(`[data-file-key="${CSS.escape(key)}"]`);
    rowEl?.scrollIntoView({ behavior: "smooth", block: "center" });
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
        <div class="rounded border border-border bg-background overflow-hidden" data-file-key={key}>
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
                      {@const highlighted = lineNum > 0 && isLineInCommentOrHighlight(file.path, lineNum, side)}
                      {@const linePrefix = line.kind === "add" ? "+" : line.kind === "del" ? "-" : " "}
                      <div
                        data-row-key={rowKey}
                        data-line-number={lineNum > 0 ? lineNum : undefined}
                        class="group flex items-stretch whitespace-pre {highlighted
                          ? 'bg-accent/15 text-textPrimary ring-1 ring-inset ring-accent/35'
                          : line.kind === 'add'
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
                            title={`Click to comment at ${file.path}:${lineNum} (Shift-click to select range)`}
                            data-testid="unified-line-comment-btn"
                            onclick={(e) =>
                              handleLineCommentClick(
                                e,
                                key,
                                file,
                                hunkIdx,
                                lineIdx,
                                lineNum,
                                side,
                                rowKey,
                                linePrefix,
                                line.text,
                              )}
                          >
                            <MessageSquarePlus size={11} />
                          </button>
                        {/if}
                        <span class="w-10 shrink-0 px-1.5 text-right select-none opacity-60">{line.oldLine ?? ""}</span>
                        <span class="w-10 shrink-0 pr-2 pl-1.5 text-right select-none opacity-60">{line.newLine ?? ""}</span>
                        <span class="w-5 shrink-0 text-center select-none">{line.kind === "add" ? "+" : line.kind === "del" ? "-" : line.kind === "meta" ? "\\" : " "}</span>
                        <span class="px-1.5 flex-1">{line.text}</span>
                      </div>
                      {#each lineComments as c (c.id)}
                        <div class="mx-4 my-1 rounded border border-accent/35 bg-accent/10 px-2.5 py-1.5 font-sans text-micro text-textPrimary space-y-1.5" data-testid="unified-inline-comment">
                          <div class="flex items-start justify-between gap-2">
                            <span class="font-mono text-accent">{c.filePath}:{c.startLine}{c.endLine > c.startLine ? `-${c.endLine}` : ""}</span>
                            {#if editingCommentId !== c.id}
                              <div class="flex items-center gap-1 shrink-0">
                                {#if onUpdateComment}
                                  <button
                                    type="button"
                                    class="gp-btn"
                                    data-variant="ghost"
                                    data-size="sm"
                                    data-testid="unified-inline-edit-btn"
                                    onclick={() => startInlineEdit(c)}
                                  >
                                    Edit
                                  </button>
                                {/if}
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
                            {:else}
                              <span class="text-micro font-medium text-accent">Editing</span>
                            {/if}
                          </div>
                          {#if editingCommentId === c.id}
                            <textarea
                              class="gp-field-multi w-full min-h-12 text-xs"
                              aria-label={`Edit review comment on ${c.filePath}:${c.startLine}`}
                              data-testid="unified-inline-edit-textarea"
                              bind:value={editingCommentNote}
                              onkeydown={(e) => {
                                if ((e.metaKey || e.ctrlKey) && e.key === "Enter") {
                                  e.preventDefault();
                                  saveInlineEdit(c.id);
                                } else if (e.key === "Escape") {
                                  e.preventDefault();
                                  cancelInlineEdit();
                                }
                              }}
                            ></textarea>
                            <div class="flex items-center justify-end gap-1.5">
                              <button type="button" class="gp-btn" data-size="sm" data-variant="ghost" onclick={cancelInlineEdit}>Cancel</button>
                              <button
                                type="button"
                                class="gp-btn"
                                data-size="sm"
                                data-variant="primary"
                                disabled={!editingCommentNote.trim()}
                                data-testid="unified-inline-save-btn"
                                onclick={() => saveInlineEdit(c.id)}
                              >
                                Save
                              </button>
                            </div>
                          {:else}
                            <p class="whitespace-pre-wrap break-words">{c.note}</p>
                          {/if}
                        </div>
                      {/each}
                      {#if draftAnchor?.rowKey === rowKey}
                        <div class="mx-4 my-1 rounded border border-accent/35 bg-surface p-2 font-sans space-y-1.5" data-testid="unified-comment-composer">
                          <div class="text-micro font-mono text-textMuted">
                            Comment on {draftAnchor.filePath}:{draftAnchor.startLine}{draftAnchor.endLine > draftAnchor.startLine ? `-${draftAnchor.endLine}` : ""}
                          </div>
                          <textarea
                            class="gp-field-multi w-full min-h-12 text-xs"
                            placeholder="Write review note for the agent…"
                            aria-label={`Review note for ${draftAnchor.filePath}:${draftAnchor.startLine}`}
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
