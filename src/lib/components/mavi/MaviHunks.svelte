<script lang="ts">
  /**
   * A list of hunks as a unified diff. Line numbers show when the agent
   * reported them (`structuredPatch`, `git diff`); a proposed edit built from
   * a request has none yet, and says so in its header instead of inventing
   * them. Signs are printed, so the diff never relies on colour alone.
   */
  import { Check, MessageSquarePlus, RotateCcw, Trash2 } from "@lucide/svelte";
  import type { MaviHunk } from "../../mavi/types";
  import type { ReviewComment, ReviewCommentSide } from "../../diff/reviewComments";

  export interface MaviInlineCommentInput {
    startLine: number;
    endLine: number;
    side: ReviewCommentSide;
    snippet: string;
    note: string;
  }

  let {
    hunks,
    numbered = true,
    maxLines = 600,
    filePath = "",
    comments = [],
    onAddComment,
    onRemoveComment,
    hunkActions = false,
    revertDisabled = false,
    revertDisabledReason = "",
    keptHunks,
    revertedHunks,
    revertingHunk = null,
    onToggleKeep,
    onRevertHunk,
  }: {
    hunks: readonly MaviHunk[];
    numbered?: boolean;
    maxLines?: number;
    filePath?: string;
    comments?: readonly ReviewComment[];
    onAddComment?: (input: MaviInlineCommentInput) => void;
    onRemoveComment?: (id: string) => void;
    hunkActions?: boolean;
    revertDisabled?: boolean;
    revertDisabledReason?: string;
    keptHunks?: ReadonlySet<number>;
    revertedHunks?: ReadonlySet<number>;
    revertingHunk?: number | null;
    onToggleKeep?: (hunkIndex: number) => void;
    onRevertHunk?: (hunkIndex: number, hunk: MaviHunk) => void;
  } = $props();

  type Line = { sign: "+" | "-" | " "; text: string; old: number | null; new: number | null };

  let blocks = $derived.by(() => {
    let budget = maxLines;
    let hidden = 0;
    const out: { header: string; hunk: MaviHunk; lines: Line[] }[] = [];
    for (const hunk of hunks) {
      let o = hunk.oldStart;
      let n = hunk.newStart;
      const lines: Line[] = [];
      for (const raw of hunk.lines) {
        const sign = (raw[0] === "+" || raw[0] === "-" ? raw[0] : " ") as Line["sign"];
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
        ? `@@ −${hunk.oldStart},${hunk.oldLines} +${hunk.newStart},${hunk.newLines}`
        : "Proposed: line numbers are known once it is applied";
      if (lines.length) out.push({ header, hunk, lines });
    }
    return { out, hidden };
  });

  let canComment = $derived(numbered && Boolean(onAddComment));
  let showHunkActions = $derived(numbered && hunkActions);

  let selection = $state<{
    blockIndex: number;
    anchorIndex: number;
    startIndex: number;
    endIndex: number;
  } | null>(null);
  let draftNote = $state("");

  function lineSide(line: Line): ReviewCommentSide {
    return line.sign === "-" ? "old" : line.sign === "+" ? "new" : "ctx";
  }

  function lineNumberFor(line: Line): number {
    const side = lineSide(line);
    return side === "old" ? (line.old ?? line.new ?? 0) : (line.new ?? line.old ?? 0);
  }

  function isLineSelected(blockIndex: number, lineIndex: number): boolean {
    if (!selection || selection.blockIndex !== blockIndex) return false;
    return lineIndex >= selection.startIndex && lineIndex <= selection.endIndex;
  }

  function selectLine(blockIndex: number, lineIndex: number, shiftKey: boolean): void {
    if (!canComment) return;
    const block = blocks.out[blockIndex];
    const line = block?.lines[lineIndex];
    if (!line || lineNumberFor(line) <= 0) return;

    if (shiftKey && selection && selection.blockIndex === blockIndex) {
      selection = {
        blockIndex,
        anchorIndex: selection.anchorIndex,
        startIndex: Math.min(selection.anchorIndex, lineIndex),
        endIndex: Math.max(selection.anchorIndex, lineIndex),
      };
    } else {
      selection = {
        blockIndex,
        anchorIndex: lineIndex,
        startIndex: lineIndex,
        endIndex: lineIndex,
      };
    }
  }

  let selectedAnchor = $derived.by(() => {
    if (!selection) return null;
    const block = blocks.out[selection.blockIndex];
    if (!block) return null;
    const slice = block.lines.slice(selection.startIndex, selection.endIndex + 1);
    const numberedLines = slice
      .map((l) => ({ line: l, num: lineNumberFor(l), side: lineSide(l) }))
      .filter((entry) => entry.num > 0);
    if (numberedLines.length === 0) return null;
    const first = numberedLines[0]!;
    const last = numberedLines[numberedLines.length - 1]!;
    const startLine = Math.min(...numberedLines.map((e) => e.num));
    const endLine = Math.max(...numberedLines.map((e) => e.num));
    return {
      startLine,
      endLine,
      side: last.side ?? first.side,
      snippet: numberedLines.map((e) => `${e.line.sign}${e.line.text}`).join("\n"),
    };
  });

  function cancelComposer(): void {
    selection = null;
    draftNote = "";
  }

  function submitComment(): void {
    if (!selectedAnchor || !draftNote.trim() || !onAddComment) return;
    onAddComment({
      startLine: selectedAnchor.startLine,
      endLine: selectedAnchor.endLine,
      side: selectedAnchor.side,
      snippet: selectedAnchor.snippet,
      note: draftNote.trim(),
    });
    selection = null;
    draftNote = "";
  }

  function commentsForLine(line: Line): ReviewComment[] {
    if (!numbered || comments.length === 0) return [];
    const num = lineNumberFor(line);
    if (num <= 0) return [];
    const side = lineSide(line);
    return comments.filter((c) => c.endLine === num && c.side === side);
  }
</script>

<div class="mavi-hunks font-mono text-meta select-text" role="table" aria-label="Changes">
  {#each blocks.out as block, b (b)}
    {@const kept = keptHunks?.has(b) ?? false}
    {@const reverted = revertedHunks?.has(b) ?? false}
    {@const reverting = revertingHunk === b}
    <div class="mavi-hunk-head px-2.5 py-1 text-micro text-textMuted flex items-center justify-between gap-2" role="row">
      <span class="truncate">{block.header}</span>
      {#if showHunkActions}
        <div class="flex items-center gap-1 shrink-0 font-sans">
          {#if reverted}
            <span class="gp-chip" data-kind="label" data-tone="neutral" data-testid="mavi-hunk-reverted-chip">Reverted</span>
          {:else}
            {#if onToggleKeep}
              <button
                type="button"
                class="gp-btn"
                data-variant={kept ? "primary" : "ghost"}
                data-size="sm"
                aria-pressed={kept}
                aria-label={kept ? `Unmark hunk ${b + 1} as kept` : `Keep hunk ${b + 1}`}
                data-testid="mavi-hunk-keep-btn"
                onclick={() => onToggleKeep(b)}
              >
                <Check size={11} aria-hidden="true" /> {kept ? "Kept" : "Keep"}
              </button>
            {/if}
            {#if onRevertHunk}
              <button
                type="button"
                class="gp-btn"
                data-variant="ghost"
                data-size="sm"
                disabled={revertDisabled || reverting}
                title={revertDisabled ? revertDisabledReason : "Revert this hunk in the local worktree"}
                aria-label={revertDisabled
                  ? `Revert hunk ${b + 1} (${revertDisabledReason || "unavailable"})`
                  : `Revert hunk ${b + 1}`}
                data-testid="mavi-hunk-revert-btn"
                onclick={() => onRevertHunk(b, block.hunk)}
              >
                <RotateCcw size={11} aria-hidden="true" /> {reverting ? "Reverting…" : "Revert hunk"}
              </button>
            {/if}
          {/if}
        </div>
      {/if}
    </div>
    {#each block.lines as line, i (i)}
      {@const num = lineNumberFor(line)}
      {@const selected = isLineSelected(b, i)}
      {@const anchoredComments = commentsForLine(line)}
      <div
        class="mavi-line flex"
        class:bg-ok-tint={line.sign === "+" && !selected}
        class:bg-danger-tint={line.sign === "-" && !selected}
        class:mavi-line-selected={selected}
        role="row"
      >
        {#if numbered}
          {#if canComment && num > 0}
            <button
              type="button"
              class="mavi-gutter flex items-center text-faint tabular-nums"
              aria-label={`Comment on line ${num}${filePath ? ` in ${filePath}` : ""} (Shift-click for range)`}
              title="Click to comment · Shift-click to select range"
              data-testid="mavi-line-gutter"
              data-line={num}
              onclick={(e) => selectLine(b, i, e.shiftKey)}
            >
              <span class="mavi-num">{line.old ?? ""}</span>
              <span class="mavi-num">{line.new ?? ""}</span>
              <span class="mavi-gutter-mark" aria-hidden="true">
                <MessageSquarePlus size={11} />
              </span>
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
      </div>

      {#if anchoredComments.length > 0}
        {#each anchoredComments as comment (comment.id)}
          <div class="mavi-comment-card font-sans text-xs flex items-start justify-between gap-2 px-2.5 py-1.5" data-testid="mavi-inline-comment-card">
            <div class="min-w-0 flex-1">
              <div class="flex items-center gap-1.5 mb-0.5">
                <span class="gp-chip font-mono" data-kind="label" data-tone="accent">
                  L{comment.startLine}{comment.endLine > comment.startLine ? `–${comment.endLine}` : ""}
                </span>
              </div>
              <p class="text-xs text-textPrimary whitespace-pre-wrap break-words">{comment.note}</p>
            </div>
            {#if onRemoveComment}
              <button
                type="button"
                class="gp-icon-btn shrink-0"
                data-size="sm"
                aria-label={`Remove comment on line ${comment.startLine}`}
                title="Remove comment"
                data-testid="mavi-inline-comment-remove"
                onclick={() => onRemoveComment(comment.id)}
              >
                <Trash2 size={12} aria-hidden="true" />
              </button>
            {/if}
          </div>
        {/each}
      {/if}

      {#if selection && selection.blockIndex === b && selection.endIndex === i && selectedAnchor}
        <div class="mavi-comment-composer font-sans text-xs px-2.5 py-2 space-y-1.5" data-testid="mavi-inline-comment-composer">
          <div class="flex items-center justify-between gap-2">
            <span class="font-mono text-micro text-accent">
              Comment · {filePath ? `${filePath}:` : "L"}{selectedAnchor.startLine}{selectedAnchor.endLine > selectedAnchor.startLine ? `–${selectedAnchor.endLine}` : ""}
            </span>
            <span class="text-micro text-textMuted">Shift-click another line for a range</span>
          </div>
          <textarea
            class="gp-field-multi w-full min-h-14 font-sans text-xs"
            placeholder="Write feedback for the agent…"
            aria-label={`Review comment for ${filePath || "file"} line ${selectedAnchor.startLine}`}
            data-testid="mavi-inline-comment-input"
            bind:value={draftNote}
            onkeydown={(e) => {
              if ((e.metaKey || e.ctrlKey) && e.key === "Enter") {
                e.preventDefault();
                submitComment();
              } else if (e.key === "Escape") {
                e.preventDefault();
                cancelComposer();
              }
            }}
          ></textarea>
          <div class="flex items-center justify-end gap-1.5">
            <button
              type="button"
              class="gp-btn"
              data-variant="ghost"
              data-size="sm"
              data-testid="mavi-inline-comment-cancel"
              onclick={cancelComposer}
            >
              Cancel
            </button>
            <button
              type="button"
              class="gp-btn"
              data-variant="primary"
              data-size="sm"
              disabled={!draftNote.trim()}
              data-testid="mavi-inline-comment-submit"
              onclick={submitComment}
            >
              Add comment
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
  .mavi-line-selected {
    background-color: rgb(var(--c-accent) / 0.14);
  }
  .mavi-gutter {
    flex: 0 0 auto;
    padding: 0;
    background: transparent;
    border: 0;
    cursor: pointer;
    position: relative;
    transition: color var(--gp-dur-instant) var(--gp-ease-effect);
  }
  .mavi-gutter:hover,
  .mavi-gutter:focus-visible {
    color: rgb(var(--c-accent));
  }
  .mavi-gutter-mark {
    display: inline-flex;
    align-items: center;
    opacity: 0;
    margin-right: 2px;
    transition: opacity var(--gp-dur-instant) var(--gp-ease-effect);
  }
  .mavi-gutter:hover .mavi-gutter-mark,
  .mavi-gutter:focus-visible .mavi-gutter-mark {
    opacity: 1;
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
  .bg-ok-tint {
    background-color: rgb(var(--c-ok) / 0.1);
  }
  .bg-danger-tint {
    background-color: rgb(var(--c-danger) / 0.1);
  }
  .mavi-comment-card {
    background: rgb(var(--c-surface) / 0.9);
    border-top: 1px solid var(--gp-edge-soft);
    border-bottom: 1px solid var(--gp-edge-soft);
  }
  .mavi-comment-composer {
    background: rgb(var(--c-surface) / 0.95);
    border-top: 1px solid var(--gp-edge);
    border-bottom: 1px solid var(--gp-edge);
  }
</style>
