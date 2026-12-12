<script lang="ts">
  /**
   * Renders a list of Mavi hunks as either a unified or side-by-side split
   * diff with syntax highlighting, intra-line word diffs, progressive line
   * expansion, copy actions, selective hunk staging, and anchored inline
   * review comments.
   *
   * Line numbers show when the agent reported them (`structuredPatch`,
   * `git diff`); a proposed edit built from a request has none yet and says
   * so in its header instead of inventing them. Signs are always printed so
   * the diff never relies on colour alone.
   */
  import { Check, Copy, MessageSquare, Trash2 } from "@lucide/svelte";
  import { copyText } from "../../desktop/clipboard";
  import { composeLineSpans } from "../../diff/highlight";
  import {
    reviewCommentsStore,
    type ReviewComment,
    type ReviewCommentSide,
  } from "../../diff/reviewComments";
  import { detectLanguageFromPath, tokenClass } from "../../files/syntaxHighlight";
  import {
    annotateMaviHunkLines,
    buildSplitRows,
    extractHunkCopyText,
    type MaviDiffLine,
    type MaviSplitRow,
  } from "../../mavi/hunkPatch";
  import type { MaviHunk } from "../../mavi/types";

  let {
    hunks,
    numbered = true,
    maxLines = 600,
    pageSize = 400,
    filePath = "",
    layout = "unified",
    canStageHunk = false,
    stageDisabledReason = null,
    onStageHunk,
    reviewScopeKey = null,
  }: {
    hunks: readonly MaviHunk[];
    numbered?: boolean;
    maxLines?: number;
    pageSize?: number;
    filePath?: string;
    layout?: "unified" | "split";
    canStageHunk?: boolean;
    stageDisabledReason?: string | null;
    onStageHunk?: (hunk: MaviHunk, hunkIndex: number) => void | Promise<void>;
    reviewScopeKey?: string | null;
  } = $props();

  let extraLines = $state(0);
  let lastResetKey = "";
  $effect(() => {
    const key = `${filePath}\u0000${hunks.length}`;
    if (key !== lastResetKey) {
      lastResetKey = key;
      extraLines = 0;
    }
  });

  let lineBudget = $derived(maxLines + extraLines);
  let language = $derived(detectLanguageFromPath(filePath));
  let canComment = $derived(Boolean(numbered && reviewScopeKey && filePath));

  let scopedComments = $derived.by(() => {
    if (!reviewScopeKey || !filePath) return [] as ReviewComment[];
    const all = $reviewCommentsStore[reviewScopeKey] ?? [];
    return all.filter((c) => c.filePath === filePath);
  });

  let copiedHunk = $state<number | null>(null);
  let copiedLineKey = $state<string | null>(null);
  let stagingHunk = $state<number | null>(null);

  interface ComposerState {
    hunkIndex: number;
    side: ReviewCommentSide;
    startLine: number;
    endLine: number;
    anchorLine: number;
    snippet: string;
  }

  let composer = $state<ComposerState | null>(null);
  let draftNote = $state("");

  // Clear any open inline composer when switching files or threads.
  $effect(() => {
    void reviewScopeKey;
    void filePath;
    composer = null;
    draftNote = "";
  });

  let blocks = $derived.by(() => {
    let budget = lineBudget;
    let hidden = 0;
    const out: {
      hunkIndex: number;
      hunk: MaviHunk;
      header: string;
      lines: MaviDiffLine[];
      splitRows: MaviSplitRow[];
    }[] = [];

    for (let hunkIndex = 0; hunkIndex < hunks.length; hunkIndex += 1) {
      const hunk = hunks[hunkIndex]!;
      const annotated = annotateMaviHunkLines(hunk, numbered);
      const visible: MaviDiffLine[] = [];
      for (const line of annotated) {
        if (budget > 0) {
          visible.push(line);
          budget -= 1;
        } else {
          hidden += 1;
        }
      }
      const header = numbered
        ? `@@ −${hunk.oldStart},${hunk.oldLines} +${hunk.newStart},${hunk.newLines}`
        : "Proposed: line numbers are known once it is applied";
      if (visible.length) {
        out.push({
          hunkIndex,
          hunk,
          header,
          lines: visible,
          splitRows: layout === "split" ? buildSplitRows(visible) : [],
        });
      }
    }
    return { out, hidden };
  });

  function lineSpans(line: MaviDiffLine) {
    const kind = line.sign === "-" ? "Removed" : line.sign === "+" ? "Added" : "Equal";
    return composeLineSpans(line.text, language, line.segments, kind);
  }

  function lineAnchor(line: MaviDiffLine): {
    side: ReviewCommentSide;
    lineNumber: number;
    snippet: string;
  } | null {
    if (!numbered) return null;
    const side: ReviewCommentSide = line.sign === "-" ? "old" : line.sign === "+" ? "new" : "ctx";
    const lineNumber = side === "old" ? (line.old ?? line.new ?? 0) : (line.new ?? line.old ?? 0);
    if (lineNumber <= 0) return null;
    return { side, lineNumber, snippet: `${line.sign}${line.text}` };
  }

  function commentsOnLine(line: MaviDiffLine): ReviewComment[] {
    if (scopedComments.length === 0) return [];
    const info = lineAnchor(line);
    if (!info) return [];
    return scopedComments.filter(
      (c) =>
        c.side === info.side &&
        info.lineNumber >= c.startLine &&
        info.lineNumber <= c.endLine,
    );
  }

  function commentsEndingAtLine(line: MaviDiffLine): ReviewComment[] {
    if (scopedComments.length === 0) return [];
    const info = lineAnchor(line);
    if (!info) return [];
    return scopedComments.filter(
      (c) => c.side === info.side && c.endLine === info.lineNumber,
    );
  }

  function isLineSelectedForComment(hunkIndex: number, line: MaviDiffLine): boolean {
    if (!composer || composer.hunkIndex !== hunkIndex) return false;
    const info = lineAnchor(line);
    if (!info) return false;
    return info.lineNumber >= composer.startLine && info.lineNumber <= composer.endLine && (composer.startLine === composer.endLine ? info.side === composer.side : true);
  }

  function isComposerAfterLine(hunkIndex: number, line: MaviDiffLine): boolean {
    if (!composer || composer.hunkIndex !== hunkIndex) return false;
    const info = lineAnchor(line);
    if (!info) return false;
    return info.lineNumber === composer.endLine && info.side === composer.side;
  }

  function openCommentGutter(
    hunkIndex: number,
    line: MaviDiffLine,
    hunkLines: readonly MaviDiffLine[],
    event: MouseEvent,
  ) {
    if (!canComment) return;
    const info = lineAnchor(line);
    if (!info) return;

    if (event.shiftKey && composer && composer.hunkIndex === hunkIndex) {
      const startLine = Math.min(composer.anchorLine, info.lineNumber);
      const endLine = Math.max(composer.anchorLine, info.lineNumber);
      const snippet = hunkLines
        .filter((candidate) => {
          const a = lineAnchor(candidate);
          return a !== null && a.lineNumber >= startLine && a.lineNumber <= endLine;
        })
        .map((candidate) => `${candidate.sign}${candidate.text}`)
        .join("\n");
      composer = {
        ...composer,
        side: info.side,
        startLine,
        endLine,
        snippet: snippet || info.snippet,
      };
      return;
    }

    composer = {
      hunkIndex,
      side: info.side,
      startLine: info.lineNumber,
      endLine: info.lineNumber,
      anchorLine: info.lineNumber,
      snippet: info.snippet,
    };
    draftNote = "";
  }

  function saveComment() {
    if (!composer || !reviewScopeKey || !filePath) return;
    const note = draftNote.trim();
    if (!note) return;
    reviewCommentsStore.add({
      scopeKey: reviewScopeKey,
      filePath,
      startLine: composer.startLine,
      endLine: composer.endLine,
      side: composer.side,
      snippet: composer.snippet,
      note,
    });
    composer = null;
    draftNote = "";
  }

  function cancelComment() {
    composer = null;
    draftNote = "";
  }

  function handleComposerKeydown(event: KeyboardEvent) {
    if (event.key === "Escape") {
      event.preventDefault();
      cancelComment();
    } else if (event.key === "Enter" && !event.shiftKey) {
      event.preventDefault();
      saveComment();
    }
  }

  async function handleCopyHunk(hunkIndex: number, hunk: MaviHunk) {
    const ok = await copyText(extractHunkCopyText(hunk));
    if (!ok) return;
    copiedHunk = hunkIndex;
    setTimeout(() => {
      if (copiedHunk === hunkIndex) copiedHunk = null;
    }, 1400);
  }

  async function handleCopyLine(key: string, text: string) {
    const ok = await copyText(text);
    if (!ok) return;
    copiedLineKey = key;
    setTimeout(() => {
      if (copiedLineKey === key) copiedLineKey = null;
    }, 1200);
  }

  async function handleStageHunk(hunkIndex: number, hunk: MaviHunk) {
    if (!onStageHunk || !canStageHunk || stagingHunk !== null) return;
    stagingHunk = hunkIndex;
    try {
      await onStageHunk(hunk, hunkIndex);
    } finally {
      if (stagingHunk === hunkIndex) stagingHunk = null;
    }
  }
</script>

{#snippet codeSpans(line: MaviDiffLine)}
  {#if line.text.length === 0}
    <span> </span>
  {:else}
    {#each lineSpans(line) as span, s (s)}
      <span
        class="{tokenClass(span.token)} {span.changed
          ? line.sign === '-'
            ? 'rounded-sm bg-danger/35 font-semibold'
            : 'rounded-sm bg-ok/35 font-semibold'
          : ''}"
      >{span.text}</span>
    {/each}
  {/if}
{/snippet}

{#snippet inlineSavedComments(comments: readonly ReviewComment[])}
  {#if comments.length > 0 && reviewScopeKey}
    <div class="mavi-comment-list px-2.5 py-1.5 space-y-1 font-sans">
      {#each comments as comment (comment.id)}
        <div
          class="mavi-saved-comment flex items-start justify-between gap-2 rounded border border-edge bg-surface px-2 py-1"
          data-testid="mavi-inline-comment"
        >
          <div class="min-w-0 flex-1">
            <div class="font-mono text-micro text-accent">
              {comment.endLine > comment.startLine
                ? `Lines ${comment.startLine}–${comment.endLine}`
                : `Line ${comment.startLine}`}
            </div>
            <p class="text-meta text-textPrimary whitespace-pre-wrap break-words">{comment.note}</p>
          </div>
          <button
            type="button"
            class="gp-icon-btn text-textMuted hover:text-danger shrink-0"
            data-size="sm"
            aria-label={`Remove comment on line ${comment.startLine}`}
            title="Remove comment"
            onclick={() => reviewCommentsStore.remove(reviewScopeKey, comment.id)}
          >
            <Trash2 size={11} aria-hidden="true" />
          </button>
        </div>
      {/each}
    </div>
  {/if}
{/snippet}

{#snippet inlineComposer()}
  {#if composer}
    <div class="mavi-composer-wrap p-2 font-sans" data-testid="mavi-inline-comment-composer">
      <div class="mavi-composer-card rounded-lg border border-accent/65 bg-surface p-2 flex flex-col gap-2">
        <div class="flex items-center justify-between gap-2">
          <span class="text-micro font-medium text-accent">
            {composer.endLine > composer.startLine
              ? `Lines ${composer.startLine}–${composer.endLine}`
              : `Line ${composer.startLine}`}
          </span>
          <span class="text-micro text-textMuted">Shift+click a line to select range</span>
        </div>
        <input
          type="text"
          class="gp-field w-full text-meta"
          placeholder="Add a review note for Mavi…"
          aria-label="Review comment note"
          bind:value={draftNote}
          onkeydown={handleComposerKeydown}
        />
        <div class="flex items-center justify-end gap-1.5">
          <button
            type="button"
            class="gp-btn"
            data-variant="ghost"
            data-size="sm"
            onclick={cancelComment}
          >
            Cancel
          </button>
          <button
            type="button"
            class="gp-btn-primary"
            data-size="sm"
            disabled={!draftNote.trim()}
            data-testid="mavi-inline-comment-save"
            onclick={saveComment}
          >
            Save comment
          </button>
        </div>
      </div>
    </div>
  {/if}
{/snippet}

<div
  class="mavi-hunks font-mono text-meta select-text"
  class:mavi-hunks-split={layout === "split"}
  role="table"
  aria-label="Changes"
>
  {#each blocks.out as block (block.hunkIndex)}
    <div class="mavi-hunk-head px-2.5 py-1 text-micro text-textMuted flex items-center justify-between gap-2" role="row">
      <span class="truncate">{block.header}</span>
      <div class="flex items-center gap-1 shrink-0 font-sans">
        {#if numbered && onStageHunk}
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            data-testid="mavi-hunk-stage"
            disabled={!canStageHunk || stagingHunk !== null}
            title={canStageHunk ? "Stage this hunk" : (stageDisabledReason ?? "Staging is unavailable")}
            onclick={() => void handleStageHunk(block.hunkIndex, block.hunk)}
          >
            {stagingHunk === block.hunkIndex ? "Staging…" : "Stage hunk"}
          </button>
        {/if}
        <button
          type="button"
          class="gp-btn"
          data-variant="ghost"
          data-size="sm"
          data-testid="mavi-hunk-copy"
          title="Copy hunk code"
          onclick={() => void handleCopyHunk(block.hunkIndex, block.hunk)}
        >
          {#if copiedHunk === block.hunkIndex}
            <Check size={11} aria-hidden="true" /> Copied
          {:else}
            Copy
          {/if}
        </button>
      </div>
    </div>

    {#if layout === "split"}
      {#each block.splitRows as row, r (r)}
        {@const left = row.left}
        {@const right = row.right}
        {@const leftComments = left ? commentsOnLine(left) : []}
        {@const rightComments = right && right !== left ? commentsOnLine(right) : []}
        {@const leftAnchor = left ? lineAnchor(left) : null}
        {@const rightAnchor = right ? lineAnchor(right) : null}
        <div class="mavi-split-row" role="row">
          <!-- Left (old) column -->
          <div
            class="mavi-split-cell group flex min-w-0"
            class:bg-danger-tint={left?.sign === "-"}
            class:mavi-line-selected={left ? isLineSelectedForComment(block.hunkIndex, left) : false}
          >
            {#if left}
              {#if numbered}
                {#if canComment && leftAnchor}
                  <button
                    type="button"
                    class="mavi-num mavi-gutter text-faint tabular-nums"
                    class:mavi-gutter-has-comment={leftComments.length > 0}
                    title="Click to comment (Shift+click for range)"
                    aria-label={`Comment on line ${leftAnchor.lineNumber}`}
                    data-testid={`mavi-gutter-old-${leftAnchor.lineNumber}`}
                    onclick={(e) => openCommentGutter(block.hunkIndex, left, block.lines, e)}
                  >
                    {#if leftComments.length > 0}
                      <MessageSquare size={10} class="text-accent shrink-0" aria-hidden="true" />
                    {/if}
                    <span>{left.old ?? ""}</span>
                  </button>
                {:else}
                  <span class="mavi-num text-faint tabular-nums" aria-hidden="true">{left.old ?? ""}</span>
                {/if}
              {/if}
              <span
                class="mavi-sign"
                class:text-danger={left.sign === "-"}
                aria-label={left.sign === "-" ? "removed" : "context"}
              >{left.sign}</span>
              <span class="whitespace-pre-wrap break-all min-w-0 flex-1 text-textPrimary">{@render codeSpans(left)}</span>
              <button
                type="button"
                class="mavi-line-copy gp-icon-btn shrink-0"
                data-size="sm"
                title="Copy line"
                aria-label="Copy line"
                onclick={() => void handleCopyLine(`s-l-${block.hunkIndex}-${r}`, left.text)}
              >
                {#if copiedLineKey === `s-l-${block.hunkIndex}-${r}`}
                  <Check size={10} aria-hidden="true" />
                {:else}
                  <Copy size={10} aria-hidden="true" />
                {/if}
              </button>
            {:else}
              <span class="mavi-split-empty flex-1"></span>
            {/if}
          </div>

          <!-- Right (new) column -->
          <div
            class="mavi-split-cell mavi-split-right group flex min-w-0"
            class:bg-ok-tint={right?.sign === "+"}
            class:mavi-line-selected={right ? isLineSelectedForComment(block.hunkIndex, right) : false}
          >
            {#if right}
              {#if numbered}
                {#if canComment && rightAnchor}
                  <button
                    type="button"
                    class="mavi-num mavi-gutter text-faint tabular-nums"
                    class:mavi-gutter-has-comment={rightComments.length > 0}
                    title="Click to comment (Shift+click for range)"
                    aria-label={`Comment on line ${rightAnchor.lineNumber}`}
                    data-testid={`mavi-gutter-new-${rightAnchor.lineNumber}`}
                    onclick={(e) => openCommentGutter(block.hunkIndex, right, block.lines, e)}
                  >
                    {#if rightComments.length > 0}
                      <MessageSquare size={10} class="text-accent shrink-0" aria-hidden="true" />
                    {/if}
                    <span>{right.new ?? ""}</span>
                  </button>
                {:else}
                  <span class="mavi-num text-faint tabular-nums" aria-hidden="true">{right.new ?? ""}</span>
                {/if}
              {/if}
              <span
                class="mavi-sign"
                class:text-ok={right.sign === "+"}
                aria-label={right.sign === "+" ? "added" : "context"}
              >{right.sign}</span>
              <span class="whitespace-pre-wrap break-all min-w-0 flex-1 text-textPrimary">{@render codeSpans(right)}</span>
              <button
                type="button"
                class="mavi-line-copy gp-icon-btn shrink-0"
                data-size="sm"
                title="Copy line"
                aria-label="Copy line"
                onclick={() => void handleCopyLine(`s-r-${block.hunkIndex}-${r}`, right.text)}
              >
                {#if copiedLineKey === `s-r-${block.hunkIndex}-${r}`}
                  <Check size={10} aria-hidden="true" />
                {:else}
                  <Copy size={10} aria-hidden="true" />
                {/if}
              </button>
            {:else}
              <span class="mavi-split-empty flex-1"></span>
            {/if}
          </div>
        </div>

        {#if left && commentsEndingAtLine(left).length > 0}
          {@render inlineSavedComments(commentsEndingAtLine(left))}
        {/if}
        {#if right && right !== left && commentsEndingAtLine(right).length > 0}
          {@render inlineSavedComments(commentsEndingAtLine(right))}
        {/if}
        {#if (left && isComposerAfterLine(block.hunkIndex, left)) || (right && isComposerAfterLine(block.hunkIndex, right))}
          {@render inlineComposer()}
        {/if}
      {/each}
    {:else}
      {#each block.lines as line, i (i)}
        {@const lineComments = commentsOnLine(line)}
        {@const anchor = lineAnchor(line)}
        {@const lineKey = `u-${block.hunkIndex}-${i}`}
        <div
          class="mavi-line group flex"
          class:bg-ok-tint={line.sign === "+"}
          class:bg-danger-tint={line.sign === "-"}
          class:mavi-line-selected={isLineSelectedForComment(block.hunkIndex, line)}
          role="row"
        >
          {#if numbered}
            {#if canComment && anchor}
              <button
                type="button"
                class="mavi-num mavi-gutter text-faint tabular-nums"
                class:mavi-gutter-has-comment={lineComments.length > 0 && line.sign === "-"}
                title="Click to comment (Shift+click for range)"
                aria-label={`Comment on line ${anchor.lineNumber}`}
                data-testid={line.sign === "-" ? `mavi-gutter-line-${anchor.lineNumber}` : undefined}
                onclick={(e) => openCommentGutter(block.hunkIndex, line, block.lines, e)}
              >
                {#if lineComments.length > 0 && line.sign === "-"}
                  <MessageSquare size={10} class="text-accent shrink-0" aria-hidden="true" />
                {/if}
                <span>{line.old ?? ""}</span>
              </button>
              <button
                type="button"
                class="mavi-num mavi-gutter text-faint tabular-nums"
                class:mavi-gutter-has-comment={lineComments.length > 0 && line.sign !== "-"}
                title="Click to comment (Shift+click for range)"
                aria-label={`Comment on line ${anchor.lineNumber}`}
                data-testid={line.sign !== "-" ? `mavi-gutter-line-${anchor.lineNumber}` : undefined}
                onclick={(e) => openCommentGutter(block.hunkIndex, line, block.lines, e)}
              >
                {#if lineComments.length > 0 && line.sign !== "-"}
                  <MessageSquare size={10} class="text-accent shrink-0" aria-hidden="true" />
                {/if}
                <span>{line.new ?? ""}</span>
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
          <span class="whitespace-pre-wrap break-all min-w-0 flex-1 text-textPrimary">{@render codeSpans(line)}</span>
          <button
            type="button"
            class="mavi-line-copy gp-icon-btn shrink-0"
            data-size="sm"
            title="Copy line"
            aria-label="Copy line"
            data-testid="mavi-line-copy"
            onclick={() => void handleCopyLine(lineKey, line.text)}
          >
            {#if copiedLineKey === lineKey}
              <Check size={10} aria-hidden="true" />
            {:else}
              <Copy size={10} aria-hidden="true" />
            {/if}
          </button>
        </div>

        {#if commentsEndingAtLine(line).length > 0}
          {@render inlineSavedComments(commentsEndingAtLine(line))}
        {/if}
        {#if isComposerAfterLine(block.hunkIndex, line)}
          {@render inlineComposer()}
        {/if}
      {/each}
    {/if}
  {/each}

  {#if blocks.hidden > 0}
    <div class="mavi-more-wrap px-2 py-1">
      <button
        type="button"
        class="gp-btn w-full justify-center"
        data-variant="ghost"
        data-size="sm"
        data-testid="mavi-hunks-show-more"
        onclick={() => (extraLines += pageSize)}
      >
        Show {Math.min(pageSize, blocks.hidden)} more line{Math.min(pageSize, blocks.hidden) === 1 ? "" : "s"}{blocks.hidden > pageSize ? ` (${blocks.hidden} hidden)` : ""}
      </button>
    </div>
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
    padding-right: 4px;
    align-items: flex-start;
  }
  .mavi-line-selected {
    background-color: rgb(var(--c-accent) / 0.12);
  }
  .mavi-num {
    flex: 0 0 auto;
    width: 3.8em;
    padding-right: 0.45em;
    text-align: right;
    user-select: none;
  }
  .mavi-gutter {
    display: inline-flex;
    align-items: center;
    justify-content: flex-end;
    gap: 2px;
    cursor: pointer;
    border-radius: var(--gp-r-xs);
    transition: color var(--gp-dur-instant) var(--gp-ease-effect),
      background-color var(--gp-dur-instant) var(--gp-ease-effect);
  }
  .mavi-gutter:hover {
    color: rgb(var(--c-accent));
    background: rgb(var(--c-accent) / 0.12);
  }
  .mavi-gutter-has-comment {
    color: rgb(var(--c-accent));
  }
  .mavi-sign {
    flex: 0 0 auto;
    width: 1.35em;
    text-align: center;
    user-select: none;
  }
  .mavi-line-copy {
    opacity: 0;
    margin-left: 4px;
    transition: opacity var(--gp-dur-instant) var(--gp-ease-effect);
  }
  .mavi-line:hover .mavi-line-copy,
  .mavi-split-cell:hover .mavi-line-copy,
  .mavi-line-copy:focus-visible {
    opacity: 1;
  }
  .mavi-split-row {
    display: grid;
    grid-template-columns: minmax(0, 1fr) minmax(0, 1fr);
    border-bottom: 1px solid var(--gp-edge-soft);
  }
  .mavi-split-cell {
    line-height: 1.55;
    padding-right: 4px;
    align-items: flex-start;
  }
  .mavi-split-right {
    border-left: 1px solid var(--gp-edge-soft);
  }
  .mavi-split-empty {
    background: rgb(var(--c-surface-hover) / 0.25);
    min-height: 1.55em;
  }
  .mavi-composer-wrap,
  .mavi-comment-list {
    background: rgb(var(--c-surface-hover) / 0.35);
    border-top: 1px solid var(--gp-edge-soft);
    border-bottom: 1px solid var(--gp-edge-soft);
  }
  .mavi-more-wrap {
    border-top: 1px solid var(--gp-edge-soft);
    background: rgb(var(--c-surface-hover) / 0.4);
  }
  .bg-ok-tint {
    background-color: rgb(var(--c-ok) / 0.1);
  }
  .bg-danger-tint {
    background-color: rgb(var(--c-danger) / 0.1);
  }
</style>
