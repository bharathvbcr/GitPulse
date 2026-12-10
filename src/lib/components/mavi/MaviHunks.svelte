<script lang="ts">
  /**
   * A list of hunks as a unified diff. Line numbers show when the agent
   * reported them (`structuredPatch`, `git diff`); a proposed edit built from
   * a request has none yet, and says so in its header instead of inventing
   * them. Signs are printed, so the diff never relies on colour alone.
   *
   * On applied/numbered hunks, callers can enable line selection + inline
   * review comments and per-hunk selective staging. Proposed edits
   * (`numbered === false`) remain strictly read-only until applied.
   */
  import { Check, MessageSquare, MessageSquarePlus } from "@lucide/svelte";
  import type { ReviewComment, ReviewCommentSide } from "../../diff/reviewComments";
  import type { MaviHunk } from "../../mavi/types";

  let {
    hunks,
    numbered = true,
    maxLines = 600,
    filePath = "",
    comments = [],
    canComment = false,
    canStageHunk = false,
    stagingHunkIndex = null,
    onAddComment,
    onStageHunk,
  }: {
    hunks: readonly MaviHunk[];
    numbered?: boolean;
    maxLines?: number;
    filePath?: string;
    comments?: readonly ReviewComment[];
    canComment?: boolean;
    canStageHunk?: boolean;
    stagingHunkIndex?: number | null;
    onAddComment?: (input: {
      filePath: string;
      startLine: number;
      endLine: number;
      side: ReviewCommentSide;
      snippet: string;
      note: string;
    }) => void;
    onStageHunk?: (hunk: MaviHunk, index: number) => void;
  } = $props();

  type Line = {
    sign: "+" | "-" | " ";
    text: string;
    old: number | null;
    new: number | null;
    side: ReviewCommentSide;
    anchorLine: number | null;
  };

  let interactiveComment = $derived(numbered && canComment && Boolean(filePath) && Boolean(onAddComment));
  let interactiveStage = $derived(numbered && canStageHunk && Boolean(onStageHunk));

  let selection = $state<{ blockIndex: number; anchorIndex: number; focusIndex: number } | null>(null);
  let dragging = $state(false);
  let composerOpen = $state(false);
  let draftNote = $state("");

  let blocks = $derived.by(() => {
    let budget = maxLines;
    let hidden = 0;
    const out: { header: string; hunk: MaviHunk; hunkIndex: number; lines: Line[] }[] = [];
    for (let hIdx = 0; hIdx < hunks.length; hIdx += 1) {
      const hunk = hunks[hIdx]!;
      let o = hunk.oldStart;
      let n = hunk.newStart;
      const lines: Line[] = [];
      for (const raw of hunk.lines) {
        const sign = (raw[0] === "+" || raw[0] === "-" ? raw[0] : " ") as Line["sign"];
        const text = raw.length ? raw.slice(1) : "";
        const oldNum = numbered && sign !== "+" ? o : null;
        const newNum = numbered && sign !== "-" ? n : null;
        const side: ReviewCommentSide = sign === "-" ? "old" : sign === "+" ? "new" : "ctx";
        const anchorLine = sign === "-" ? oldNum : (newNum ?? oldNum);
        const line: Line = {
          sign,
          text,
          old: oldNum,
          new: newNum,
          side,
          anchorLine,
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
        ? `@@ −${hunk.oldStart},${hunk.oldLines} +${hunk.newStart},${hunk.newLines}`
        : "Proposed: line numbers are known once it is applied";
      if (lines.length) out.push({ header, hunk, hunkIndex: hIdx, lines });
    }
    return { out, hidden };
  });

  let selectedRange = $derived.by(() => {
    if (!selection) return null;
    const block = blocks.out[selection.blockIndex];
    if (!block) return null;
    const startIdx = Math.max(0, Math.min(selection.anchorIndex, selection.focusIndex));
    const endIdx = Math.min(block.lines.length - 1, Math.max(selection.anchorIndex, selection.focusIndex));
    const slice = block.lines.slice(startIdx, endIdx + 1).filter((l) => l.anchorLine !== null);
    if (slice.length === 0) return null;
    const first = slice[0]!;
    const last = slice[slice.length - 1]!;
    const lineNums = slice.map((l) => l.anchorLine!).filter((n) => n > 0);
    if (lineNums.length === 0) return null;
    return {
      blockIndex: selection.blockIndex,
      startIdx,
      endIdx,
      startLine: Math.min(...lineNums),
      endLine: Math.max(...lineNums),
      side: first.side === last.side ? first.side : "new",
      snippet: slice.map((l) => `${l.sign}${l.text}`).join("\n"),
    };
  });

  function isLineSelected(blockIndex: number, lineIndex: number): boolean {
    return (
      selectedRange !== null &&
      selectedRange.blockIndex === blockIndex &&
      lineIndex >= selectedRange.startIdx &&
      lineIndex <= selectedRange.endIdx
    );
  }

  function lineCommentCount(line: Line): number {
    if (!numbered || !filePath || comments.length === 0 || line.anchorLine === null) return 0;
    return comments.filter(
      (c) =>
        c.filePath === filePath &&
        c.side === line.side &&
        line.anchorLine! >= c.startLine &&
        line.anchorLine! <= c.endLine,
    ).length;
  }

  function startSelect(blockIndex: number, lineIndex: number, shiftKey: boolean) {
    if (!interactiveComment) return;
    if (shiftKey && selection && selection.blockIndex === blockIndex) {
      selection = { blockIndex, anchorIndex: selection.anchorIndex, focusIndex: lineIndex };
    } else {
      selection = { blockIndex, anchorIndex: lineIndex, focusIndex: lineIndex };
      dragging = true;
    }
  }

  function extendSelect(blockIndex: number, lineIndex: number) {
    if (!dragging || !selection || selection.blockIndex !== blockIndex) return;
    selection = { ...selection, focusIndex: lineIndex };
  }

  function finishSelect() {
    dragging = false;
  }

  function openCommentForLine(blockIndex: number, lineIndex: number, event: MouseEvent) {
    event.stopPropagation();
    if (!interactiveComment) return;
    if (!isLineSelected(blockIndex, lineIndex)) {
      selection = { blockIndex, anchorIndex: lineIndex, focusIndex: lineIndex };
    }
    composerOpen = true;
  }

  function cancelComment() {
    composerOpen = false;
    draftNote = "";
  }

  function saveComment() {
    if (!interactiveComment || !selectedRange || !draftNote.trim()) return;
    onAddComment?.({
      filePath,
      startLine: selectedRange.startLine,
      endLine: selectedRange.endLine,
      side: selectedRange.side,
      snippet: selectedRange.snippet,
      note: draftNote.trim(),
    });
    draftNote = "";
    composerOpen = false;
    selection = null;
  }

  function onComposerKeydown(event: KeyboardEvent) {
    if (event.key === "Escape") {
      event.preventDefault();
      cancelComment();
    } else if (event.key === "Enter" && (event.metaKey || event.ctrlKey)) {
      event.preventDefault();
      saveComment();
    }
  }
</script>

<svelte:window onpointerup={finishSelect} />

<div class="mavi-hunks font-mono text-meta select-text" role="table" aria-label="Changes">
  {#each blocks.out as block, b (b)}
    <div class="mavi-hunk-head px-2.5 py-1 text-micro text-textMuted flex items-center gap-2" role="row">
      <span class="truncate">{block.header}</span>
      {#if interactiveStage}
        <button
          type="button"
          class="gp-btn ml-auto shrink-0"
          data-variant="ghost"
          data-size="sm"
          data-testid="mavi-stage-hunk-btn"
          disabled={stagingHunkIndex === block.hunkIndex}
          onclick={() => onStageHunk?.(block.hunk, block.hunkIndex)}
        >
          <Check size={11} aria-hidden="true" />
          {stagingHunkIndex === block.hunkIndex ? "Staging…" : "Stage hunk"}
        </button>
      {/if}
    </div>
    {#each block.lines as line, i (i)}
      {@const selected = isLineSelected(b, i)}
      {@const count = lineCommentCount(line)}
      <div
        class="mavi-line flex items-start group"
        class:bg-ok-tint={line.sign === "+" && !selected}
        class:bg-danger-tint={line.sign === "-" && !selected}
        class:mavi-line-selected={selected}
        role="row"
        tabindex="-1"
        data-selected={selected ? "true" : undefined}
        onpointerenter={() => extendSelect(b, i)}
      >
        {#if interactiveComment}
          <button
            type="button"
            class="mavi-comment-trigger shrink-0"
            class:mavi-comment-trigger-visible={selected || count > 0}
            aria-label={line.anchorLine ? `Add review comment on line ${line.anchorLine}` : "Add review comment"}
            title={selected && selectedRange && selectedRange.endLine > selectedRange.startLine
              ? `Comment on lines ${selectedRange.startLine}-${selectedRange.endLine}`
              : line.anchorLine
                ? `Comment on line ${line.anchorLine}`
                : "Comment"}
            data-testid="mavi-line-comment-trigger"
            onclick={(e) => openCommentForLine(b, i, e)}
          >
            <MessageSquarePlus size={11} aria-hidden="true" />
          </button>
        {/if}
        {#if numbered}
          {#if interactiveComment}
            <button
              type="button"
              class="mavi-gutter flex shrink-0"
              aria-label={line.anchorLine ? `Select line ${line.anchorLine}` : "Select line"}
              data-testid="mavi-line-select"
              onpointerdown={(e) => {
                if (e.button !== 0) return;
                e.preventDefault();
                startSelect(b, i, e.shiftKey);
              }}
            >
              <span class="mavi-num text-faint tabular-nums">{line.old ?? ""}</span>
              <span class="mavi-num text-faint tabular-nums">{line.new ?? ""}</span>
            </button>
          {:else}
            <span class="mavi-num text-faint tabular-nums" aria-hidden="true">{line.old ?? ""}</span>
            <span class="mavi-num text-faint tabular-nums" aria-hidden="true">{line.new ?? ""}</span>
          {/if}
        {/if}
        <span
          class="mavi-sign"
          class:text-ok={line.sign === "+"}
          class:text-danger={line.sign === "-"}
          aria-label={line.sign === "+" ? "added" : line.sign === "-" ? "removed" : "context"}
        >{line.sign}</span>
        <span class="whitespace-pre-wrap break-all min-w-0 flex-1 text-textPrimary">{line.text || " "}</span>
        {#if count > 0}
          <span
            class="mavi-comment-badge inline-flex items-center gap-0.5 text-micro text-accent shrink-0 ml-1"
            data-testid="mavi-hunk-comment-badge"
            title={`${count} review comment${count === 1 ? "" : "s"}`}
          >
            <MessageSquare size={10} aria-hidden="true" />{count}
          </span>
        {/if}
      </div>

      {#if interactiveComment && selectedRange && selectedRange.blockIndex === b && selectedRange.endIdx === i}
        {#if composerOpen}
          <div class="mavi-inline-composer px-2.5 py-2 font-sans" data-testid="mavi-inline-comment-composer">
            <div class="flex items-center justify-between gap-2 mb-1.5">
              <span class="text-micro font-mono text-textMuted truncate">
                {filePath}:{selectedRange.endLine > selectedRange.startLine
                  ? `${selectedRange.startLine}-${selectedRange.endLine}`
                  : selectedRange.startLine}
              </span>
              <span class="text-micro text-faint">⌘/Ctrl+Enter to save</span>
            </div>
            <textarea
              class="gp-field-multi w-full text-xs resize-y min-h-[56px]"
              rows="2"
              placeholder="Leave a review note for the agent…"
              data-testid="mavi-inline-comment-input"
              bind:value={draftNote}
              onkeydown={onComposerKeydown}
            ></textarea>
            <div class="flex items-center justify-end gap-1.5 mt-1.5">
              <button type="button" class="gp-btn" data-variant="ghost" data-size="sm" onclick={cancelComment}>
                Cancel
              </button>
              <button
                type="button"
                class="gp-btn"
                data-variant="primary"
                data-size="sm"
                data-testid="mavi-inline-comment-save"
                disabled={!draftNote.trim()}
                onclick={saveComment}
              >
                Save comment
              </button>
            </div>
          </div>
        {:else}
          <div class="mavi-selection-bar px-2.5 py-1 font-sans flex items-center justify-between gap-2" data-testid="mavi-selection-bar">
            <span class="text-micro font-mono text-textMuted">
              Selected {selectedRange.endLine > selectedRange.startLine
                ? `L${selectedRange.startLine}–L${selectedRange.endLine}`
                : `L${selectedRange.startLine}`}
            </span>
            <div class="flex items-center gap-1">
              <button
                type="button"
                class="gp-btn"
                data-variant="primary"
                data-size="sm"
                data-testid="mavi-selection-comment-btn"
                onclick={() => (composerOpen = true)}
              >
                <MessageSquarePlus size={11} aria-hidden="true" /> Comment
              </button>
              <button
                type="button"
                class="gp-btn"
                data-variant="ghost"
                data-size="sm"
                onclick={() => (selection = null)}
              >
                Clear
              </button>
            </div>
          </div>
        {/if}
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
  .mavi-line-selected {
    background-color: rgb(var(--c-accent) / 0.16);
  }
  .mavi-comment-trigger {
    flex: 0 0 auto;
    width: 1.5em;
    height: 1.55em;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    color: rgb(var(--c-accent));
    opacity: 0;
    cursor: pointer;
    background: transparent;
    border: 0;
    padding: 0;
    transition: opacity var(--gp-dur-instant) var(--gp-ease-effect);
  }
  .mavi-line:hover .mavi-comment-trigger,
  .mavi-comment-trigger:focus-visible,
  .mavi-comment-trigger-visible {
    opacity: 1;
  }
  .mavi-gutter {
    background: transparent;
    border: 0;
    padding: 0;
    cursor: pointer;
    user-select: none;
  }
  .mavi-num {
    flex: 0 0 auto;
    width: 3.25em;
    padding-right: 0.5em;
    text-align: right;
    user-select: none;
  }
  .mavi-sign {
    flex: 0 0 auto;
    width: 1.35em;
    text-align: center;
    user-select: none;
  }
  .mavi-inline-composer,
  .mavi-selection-bar {
    background: rgb(var(--c-surface) / 0.9);
    border-top: 1px solid var(--gp-edge-soft);
    border-bottom: 1px solid var(--gp-edge-soft);
  }
  .bg-ok-tint {
    background-color: rgb(var(--c-ok) / 0.1);
  }
  .bg-danger-tint {
    background-color: rgb(var(--c-danger) / 0.1);
  }
</style>
