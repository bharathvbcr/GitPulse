<script lang="ts">
  /**
   * A list of hunks as a unified diff. Line numbers show when the agent
   * reported them (`structuredPatch`, `git diff`); a proposed edit built from
   * a request has none yet, and says so in its header instead of inventing
   * them. Signs are printed, so the diff never relies on colour alone.
   *
   * When `interactive` and `numbered` are enabled, clicking a line gutter or
   * dragging across contiguous gutters opens an inline comment composer, while
   * dragging inside `.mavi-line-text` preserves native text copy selection.
   */
  import { Pencil, Plus, Trash2, Undo2 } from "@lucide/svelte";
  import type { ReviewComment, ReviewCommentSide } from "../../diff/reviewComments";
  import type { MaviHunk } from "../../mavi/types";

  export interface MaviCommentDraft {
    readonly startLine: number;
    readonly endLine: number;
    readonly side: ReviewCommentSide;
    readonly snippet: string;
    readonly note: string;
  }

  let {
    hunks,
    numbered = true,
    maxLines = 600,
    interactive = false,
    canRevert = false,
    revertingHunkIndex = null,
    disabledReason = null,
    comments = [],
    onSaveComment,
    onUpdateComment,
    onDeleteComment,
    onRevertHunk,
  }: {
    hunks: readonly MaviHunk[];
    numbered?: boolean;
    maxLines?: number;
    interactive?: boolean;
    canRevert?: boolean;
    revertingHunkIndex?: number | null;
    disabledReason?: string | null;
    comments?: readonly ReviewComment[];
    onSaveComment?: (draft: MaviCommentDraft) => void;
    onUpdateComment?: (id: string, note: string) => void;
    onDeleteComment?: (id: string) => void;
    onRevertHunk?: (hunk: MaviHunk, hunkIndex: number) => void;
  } = $props();

  type Line = {
    sign: "+" | "-" | " ";
    text: string;
    old: number | null;
    new: number | null;
  };

  type Block = {
    hunkIndex: number;
    hunk: MaviHunk;
    header: string;
    hasChanges: boolean;
    lines: Line[];
  };

  let canComment = $derived(interactive && numbered && Boolean(onSaveComment));
  let showRevert = $derived(canRevert && numbered && Boolean(onRevertHunk));

  let blocks = $derived.by(() => {
    let budget = maxLines;
    let hidden = 0;
    const out: Block[] = [];
    for (let hunkIndex = 0; hunkIndex < hunks.length; hunkIndex += 1) {
      const hunk = hunks[hunkIndex]!;
      let o = hunk.oldStart;
      let n = hunk.newStart;
      let hasChanges = false;
      const lines: Line[] = [];
      for (const raw of hunk.lines) {
        const sign = (raw[0] === "+" || raw[0] === "-" ? raw[0] : " ") as Line["sign"];
        if (sign === "+" || sign === "-") hasChanges = true;
        const text = raw.length ? raw.slice(1) : "";
        const line: Line = {
          sign,
          text,
          old: numbered && sign !== "+" ? o : null,
          new: numbered && sign !== "-" ? n : null,
        };
        if (sign !== "+") o += 1;
        if (sign !== "-") n += 1;
        if (budget > 0) {
          lines.push(line);
          budget -= 1;
        } else {
          hidden += 1;
        }
      }
      const header = numbered
        ? `@@ −${hunk.oldStart},${hunk.oldLines} +${hunk.newStart},${hunk.newLines} @@`
        : "Proposed: line numbers are known once it is applied";
      if (lines.length) out.push({ hunkIndex, hunk, header, hasChanges, lines });
    }
    return { out, hidden };
  });

  type DragState = {
    hunkIndex: number;
    anchorIdx: number;
    currentIdx: number;
  };

  type ActiveComposer = {
    hunkIndex: number;
    anchorLineIdx: number;
    startLine: number;
    endLine: number;
    side: ReviewCommentSide;
    snippet: string;
  };

  let dragState = $state<DragState | null>(null);
  let composer = $state<ActiveComposer | null>(null);
  let draftNote = $state("");
  let editingId = $state<string | null>(null);
  let editNote = $state("");

  function lineAnchor(line: Line): { lineNumber: number; side: ReviewCommentSide } | null {
    if (line.sign === "-") {
      if (line.old === null || line.old <= 0) return null;
      return { lineNumber: line.old, side: "old" };
    }
    if (line.sign === "+") {
      if (line.new === null || line.new <= 0) return null;
      return { lineNumber: line.new, side: "new" };
    }
    const lineNumber = line.new ?? line.old;
    if (lineNumber === null || lineNumber <= 0) return null;
    return { lineNumber, side: "ctx" };
  }

  function openComposerForRange(block: Block, fromIdx: number, toIdx: number) {
    if (!canComment) return;
    const lo = Math.max(0, Math.min(fromIdx, toIdx));
    const hi = Math.min(block.lines.length - 1, Math.max(fromIdx, toIdx));
    const slice = block.lines.slice(lo, hi + 1);
    const anchored = slice
      .map((line) => ({ line, info: lineAnchor(line) }))
      .filter((entry): entry is { line: Line; info: { lineNumber: number; side: ReviewCommentSide } } => entry.info !== null);
    if (anchored.length === 0) return;

    const allOld = anchored.every((e) => e.info.side === "old");
    const hasNew = anchored.some((e) => e.info.side === "new");
    const side: ReviewCommentSide = allOld ? "old" : hasNew ? "new" : "ctx";

    const numbers = anchored
      .map((e) => (side === "old" ? (e.line.old ?? e.info.lineNumber) : (e.line.new ?? e.info.lineNumber)))
      .filter((n) => n > 0);
    if (numbers.length === 0) return;

    const startLine = Math.min(...numbers);
    const endLine = Math.max(...numbers);
    const snippet = anchored.map((e) => `${e.line.sign}${e.line.text}`).join("\n");

    composer = {
      hunkIndex: block.hunkIndex,
      anchorLineIdx: hi,
      startLine,
      endLine,
      side,
      snippet,
    };
    draftNote = "";
  }

  function onLinePointerDown(block: Block, lineIdx: number, event: PointerEvent) {
    if (!canComment || event.button !== 0) return;
    // A drag that starts on the code itself is a TEXT selection, not a
    // line-range selection. Both gestures live on the same row, so the split
    // is by where the pointer went down: the gutter drags a comment range,
    // the text drags a native copy selection.
    if ((event.target as Element | null)?.closest?.(".mavi-line-text")) return;
    if ((event.target as Element | null)?.closest?.("button")) return;
    event.preventDefault();
    dragState = {
      hunkIndex: block.hunkIndex,
      anchorIdx: lineIdx,
      currentIdx: lineIdx,
    };
  }

  function onLinePointerEnter(block: Block, lineIdx: number) {
    if (!dragState || dragState.hunkIndex !== block.hunkIndex) return;
    dragState = { ...dragState, currentIdx: lineIdx };
  }

  function finishDrag() {
    if (!dragState) return;
    const current = dragState;
    dragState = null;
    const block = blocks.out.find((b) => b.hunkIndex === current.hunkIndex);
    if (!block) return;
    openComposerForRange(block, current.anchorIdx, current.currentIdx);
  }

  function isLineInSelection(hunkIndex: number, lineIdx: number): boolean {
    if (dragState && dragState.hunkIndex === hunkIndex) {
      const lo = Math.min(dragState.anchorIdx, dragState.currentIdx);
      const hi = Math.max(dragState.anchorIdx, dragState.currentIdx);
      return lineIdx >= lo && lineIdx <= hi;
    }
    if (composer && composer.hunkIndex === hunkIndex) {
      return lineIdx === composer.anchorLineIdx;
    }
    return false;
  }

  function commentsForLine(line: Line): ReviewComment[] {
    if (comments.length === 0) return [];
    return comments.filter((c) => {
      if (c.side === "old") return line.sign === "-" && line.old === c.endLine;
      if (c.side === "new") return line.sign === "+" && line.new === c.endLine;
      return line.sign === " " && (line.new === c.endLine || line.old === c.endLine);
    });
  }

  function formatAnchorLabel(startLine: number, endLine: number, side: ReviewCommentSide): string {
    const range = endLine > startLine ? `L${startLine}–${endLine}` : `L${startLine}`;
    return side === "old" ? `${range} (old)` : range;
  }

  function submitDraft() {
    if (!composer || !draftNote.trim() || !onSaveComment) return;
    onSaveComment({
      startLine: composer.startLine,
      endLine: composer.endLine,
      side: composer.side,
      snippet: composer.snippet,
      note: draftNote.trim(),
    });
    composer = null;
    draftNote = "";
  }

  function cancelDraft() {
    composer = null;
    draftNote = "";
  }

  function handleComposerKeydown(event: KeyboardEvent) {
    if (event.key === "Escape") {
      event.preventDefault();
      cancelDraft();
      return;
    }
    if (event.key === "Enter" && (event.metaKey || event.ctrlKey)) {
      event.preventDefault();
      submitDraft();
    }
  }

  function startEdit(comment: ReviewComment) {
    editingId = comment.id;
    editNote = comment.note;
  }

  function cancelEdit() {
    editingId = null;
    editNote = "";
  }

  function saveEdit(id: string) {
    const trimmed = editNote.trim();
    if (!trimmed) {
      onDeleteComment?.(id);
    } else {
      onUpdateComment?.(id, trimmed);
    }
    editingId = null;
    editNote = "";
  }

  function handleEditKeydown(event: KeyboardEvent, id: string) {
    if (event.key === "Escape") {
      event.preventDefault();
      cancelEdit();
      return;
    }
    if (event.key === "Enter" && (event.metaKey || event.ctrlKey)) {
      event.preventDefault();
      saveEdit(id);
    }
  }
</script>

<svelte:window onpointerup={finishDrag} />

<div class="mavi-hunks font-mono text-meta select-text" role="table" aria-label="Changes">
  {#each blocks.out as block (block.hunkIndex)}
    <div
      class="mavi-hunk-head px-2.5 py-1 text-micro text-textMuted flex items-center justify-between gap-2"
      role="row"
      title={!numbered && disabledReason ? disabledReason : undefined}
    >
      <span class="truncate">{block.header}</span>
      {#if showRevert && block.hasChanges}
        <button
          type="button"
          class="gp-btn shrink-0 font-sans"
          data-variant="ghost"
          data-size="sm"
          data-testid="mavi-revert-hunk"
          disabled={revertingHunkIndex === block.hunkIndex}
          title="Revert this hunk in the working tree"
          onclick={() => onRevertHunk?.(block.hunk, block.hunkIndex)}
        >
          <Undo2 size={11} aria-hidden="true" />
          {revertingHunkIndex === block.hunkIndex ? "Reverting…" : "Revert hunk"}
        </button>
      {/if}
    </div>
    {#each block.lines as line, lineIdx (lineIdx)}
      {@const lineComments = commentsForLine(line)}
      {@const selected = isLineInSelection(block.hunkIndex, lineIdx)}
      {@const anchor = canComment ? lineAnchor(line) : null}
      <div
        class="mavi-line flex"
        class:mavi-line-interactive={canComment}
        class:mavi-line-selected={selected}
        class:bg-ok-tint={line.sign === "+"}
        class:bg-danger-tint={line.sign === "-"}
        role="row"
        tabindex={canComment ? -1 : undefined}
        onpointerdown={(event) => onLinePointerDown(block, lineIdx, event)}
        onpointerenter={() => onLinePointerEnter(block, lineIdx)}
      >
        {#if canComment}
          <span class="mavi-gutter-col">
            {#if anchor}
              <button
                type="button"
                class="gp-icon-btn mavi-gutter-plus"
                data-size="sm"
                data-testid="mavi-add-line-comment"
                aria-label={`Add comment on ${formatAnchorLabel(anchor.lineNumber, anchor.lineNumber, anchor.side)}`}
                title="Click to comment on this line, or drag across line numbers for a range"
                onclick={() => openComposerForRange(block, lineIdx, lineIdx)}
              >
                <Plus size={11} aria-hidden="true" />
              </button>
            {/if}
          </span>
        {/if}
        {#if numbered}
          <span class="mavi-num text-faint tabular-nums" aria-hidden="true">{line.old ?? ""}</span>
          <span class="mavi-num text-faint tabular-nums" aria-hidden="true">{line.new ?? ""}</span>
        {/if}
        <span
          class="mavi-sign"
          class:text-ok={line.sign === "+"}
          class:text-danger={line.sign === "-"}
          aria-label={line.sign === "+" ? "added" : line.sign === "-" ? "removed" : "context"}
        >{line.sign}</span>
        <span class="mavi-line-text whitespace-pre-wrap break-all min-w-0 flex-1 text-textPrimary">{line.text || " "}</span>
      </div>

      {#if lineComments.length > 0}
        <div class="mavi-comment-list font-sans" role="row">
          {#each lineComments as comment (comment.id)}
            <div class="mavi-comment-card" data-testid="mavi-inline-comment">
              {#if editingId === comment.id}
                <div class="flex flex-col gap-1.5">
                  <div class="flex items-center justify-between gap-2 text-micro text-textMuted">
                    <span class="font-mono text-accent">{formatAnchorLabel(comment.startLine, comment.endLine, comment.side)}</span>
                    <span>Edit comment</span>
                  </div>
                  <textarea
                    class="gp-field-multi w-full text-xs"
                    rows="2"
                    aria-label="Edit review comment"
                    bind:value={editNote}
                    onkeydown={(event) => handleEditKeydown(event, comment.id)}
                  ></textarea>
                  <div class="flex items-center justify-end gap-1.5">
                    <button type="button" class="gp-btn" data-variant="ghost" data-size="sm" onclick={cancelEdit}>Cancel</button>
                    <button
                      type="button"
                      class="gp-btn"
                      data-variant="primary"
                      data-size="sm"
                      onclick={() => saveEdit(comment.id)}
                    >
                      Save
                    </button>
                  </div>
                </div>
              {:else}
                <div class="flex items-start gap-2">
                  <span class="font-mono text-micro text-accent shrink-0 pt-0.5">{formatAnchorLabel(comment.startLine, comment.endLine, comment.side)}</span>
                  <p class="text-xs text-textPrimary min-w-0 flex-1 whitespace-pre-wrap break-words">{comment.note}</p>
                  <div class="flex items-center gap-0.5 shrink-0">
                    {#if onUpdateComment}
                      <button
                        type="button"
                        class="gp-icon-btn"
                        data-size="sm"
                        aria-label="Edit comment"
                        title="Edit comment"
                        onclick={() => startEdit(comment)}
                      >
                        <Pencil size={11} aria-hidden="true" />
                      </button>
                    {/if}
                    {#if onDeleteComment}
                      <button
                        type="button"
                        class="gp-icon-btn"
                        data-size="sm"
                        aria-label="Delete comment"
                        title="Delete comment"
                        onclick={() => onDeleteComment?.(comment.id)}
                      >
                        <Trash2 size={11} aria-hidden="true" />
                      </button>
                    {/if}
                  </div>
                </div>
              {/if}
            </div>
          {/each}
        </div>
      {/if}

      {#if composer && composer.hunkIndex === block.hunkIndex && composer.anchorLineIdx === lineIdx}
        <div class="mavi-comment-composer font-sans" data-testid="mavi-comment-composer" role="row">
          <div class="flex items-center justify-between gap-2 text-micro text-textMuted mb-1.5">
            <span>
              Comment on
              <span class="font-mono text-ok">{formatAnchorLabel(composer.startLine, composer.endLine, composer.side)}</span>
            </span>
          </div>
          <textarea
            class="gp-field-multi w-full text-xs"
            rows="2"
            placeholder="Write a review comment for Mavi…"
            aria-label="Review comment"
            bind:value={draftNote}
            onkeydown={handleComposerKeydown}
          ></textarea>
          <div class="flex items-center justify-end gap-1.5 mt-2">
            <button type="button" class="gp-btn" data-variant="ghost" data-size="sm" onclick={cancelDraft}>Cancel</button>
            <button
              type="button"
              class="gp-btn"
              data-variant="primary"
              data-size="sm"
              data-testid="mavi-save-comment"
              disabled={!draftNote.trim()}
              onclick={submitDraft}
            >
              Save comment
            </button>
          </div>
        </div>
      {/if}
    {/each}
  {/each}
  {#if blocks.hidden > 0}
    <div class="px-2.5 py-1.5 text-micro text-textMuted">{blocks.hidden} more lines not shown</div>
  {/if}
</div>

<style>
  .mavi-hunks {
    border-radius: var(--gp-r-sm);
    overflow: hidden;
    border: 1px solid var(--gp-edge);
  }
  .mavi-hunk-head {
    background: rgb(var(--c-surface-hover) / 0.65);
    border-bottom: 1px solid var(--gp-edge-soft);
  }
  .mavi-line {
    line-height: 1.55;
    padding-right: 8px;
  }
  .mavi-line-interactive:hover {
    background-color: rgb(var(--c-surface-hover) / 0.45);
  }
  .mavi-line-selected {
    background-color: rgb(var(--c-accent) / 0.16);
  }
  .mavi-gutter-col {
    flex: 0 0 auto;
    width: 1.6em;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    user-select: none;
  }
  .mavi-gutter-plus {
    opacity: 0;
  }
  .mavi-line:hover .mavi-gutter-plus,
  .mavi-gutter-plus:focus-visible {
    opacity: 1;
  }
  .mavi-num {
    flex: 0 0 auto;
    width: 3.25em;
    padding-right: 0.5em;
    text-align: right;
    user-select: none;
  }
  .mavi-line-interactive .mavi-num {
    cursor: pointer;
  }
  .mavi-sign {
    flex: 0 0 auto;
    width: 1.35em;
    text-align: center;
    user-select: none;
  }
  .bg-ok-tint {
    background-color: rgb(var(--c-ok) / 0.1);
  }
  .bg-danger-tint {
    background-color: rgb(var(--c-danger) / 0.1);
  }
  .mavi-comment-list {
    padding: 6px 8px;
    background: rgb(var(--c-surface) / 0.85);
    border-top: 1px solid var(--gp-edge-soft);
    border-bottom: 1px solid var(--gp-edge-soft);
    display: flex;
    flex-direction: column;
    gap: 6px;
  }
  .mavi-comment-card {
    padding: 6px 8px;
    border-radius: var(--gp-r-sm);
    background: rgb(var(--c-surface-hover) / 0.5);
    border: 1px solid var(--gp-edge-soft);
  }
  .mavi-comment-composer {
    padding: 8px 10px;
    background: rgb(var(--c-surface) / 0.92);
    border-top: 1px solid var(--gp-edge-soft);
    border-bottom: 1px solid var(--gp-edge-soft);
  }
</style>
