<script lang="ts">
  /**
   * Shared interactive unified diff hunk renderer used by both `MaviChanges.svelte`
   * and `DiffViewer.svelte` (unified mode).
   *
   * Decoupled from `repoStore` and `maviStore` by design: accepts only pure data
   * props, callbacks, and Svelte snippets so both surfaces share identical gutter
   * line-range selection, inline comment indicators, inline comment composer, and
   * hunk header action slots.
   */
  import type { Snippet } from "svelte";
  import { MessageSquare, MessageSquarePlus, Pencil, Trash2 } from "@lucide/svelte";
  import type { MaviHunk } from "../mavi/types";
  import type { AnnotatedDiffLine } from "../diff/wordDiff";
  import type {
    AddReviewCommentInput,
    ReviewComment,
    ReviewCommentSide,
  } from "../diff/reviewComments";
  import VirtualList from "./VirtualList.svelte";
  import { LAYERS } from "../ui/layers";

  export interface CommentComposerDraft {
    filePath: string;
    startLine: number;
    endLine: number;
    side: ReviewCommentSide;
    snippet: string;
  }

  interface NormalizedLine {
    readonly key: string;
    readonly hunkIndex: number;
    readonly lineIndex: number;
    readonly sign: "+" | "-" | " ";
    readonly text: string;
    readonly old: number | null;
    readonly new: number | null;
    readonly side: ReviewCommentSide;
    readonly anchorLine: number | null;
  }

  interface NormalizedHunkBlock {
    readonly hunk: MaviHunk;
    readonly hunkIndex: number;
    readonly header: string;
    readonly lines: NormalizedLine[];
  }

  interface Props {
    // ---- Mode A: Normalized MaviHunk[] mode (e.g. MaviChanges) ----
    hunks?: readonly MaviHunk[];
    filePath?: string;
    numbered?: boolean;
    readOnly?: boolean;
    maxLines?: number;
    comments?: readonly ReviewComment[];
    onAddComment?: (input: Omit<AddReviewCommentInput, "scopeKey">) => void;
    onUpdateComment?: (id: string, note: string) => void;
    onRemoveComment?: (id: string) => void;
    hunkActions?: Snippet<[MaviHunk, number]>;

    // ---- Mode B: Virtualized unified lines mode (e.g. DiffViewer) ----
    lines?: readonly AnnotatedDiffLine[];
    virtualize?: boolean;
    rowHeight?: number;
    overscan?: number;
    contentWidth?: boolean;
    scrollTop?: number;
    wrapping?: boolean;
    gutterDigits?: number;
    selectable?: boolean;
    selectionDisabled?: boolean;
    selectionDisabledTitle?: string;
    selectedLines?: ReadonlySet<number>;
    onToggleLine?: (index: number) => void;
    onLinePointerDown?: (index: number, event: PointerEvent) => void;
    onLinePointerEnter?: (index: number) => void;
    onLinePointerUp?: () => void;
    lineCommentCount?: (index: number) => number;
    onOpenCommentForLine?: (index: number) => void;
    prepareRow?: (index: number) => AnnotatedDiffLine | undefined;
    codeLine?: Snippet<[AnnotatedDiffLine, number]>;
    fileHeader?: Snippet<[AnnotatedDiffLine, number]>;
    hunkHeader?: Snippet<[AnnotatedDiffLine, number]>;
    listClass?: string;

    // ---- Shared controlled comment composer (optional, for Mode B) ----
    composer?: CommentComposerDraft | null;
    composerNote?: string;
    onSubmitComposer?: () => void;
    onCancelComposer?: () => void;
  }

  let {
    hunks,
    filePath = "",
    numbered = true,
    readOnly = false,
    maxLines = 600,
    comments = [],
    onAddComment,
    onUpdateComment,
    onRemoveComment,
    hunkActions,

    lines,
    virtualize = true,
    rowHeight = 22,
    overscan = 12,
    contentWidth = true,
    scrollTop = $bindable(0),
    wrapping = false,
    gutterDigits = 3,
    selectable = false,
    selectionDisabled = false,
    selectionDisabledTitle,
    selectedLines,
    onToggleLine,
    onLinePointerDown,
    onLinePointerEnter,
    onLinePointerUp,
    lineCommentCount,
    onOpenCommentForLine,
    prepareRow,
    codeLine,
    fileHeader,
    hunkHeader,
    listClass = "flex-1 min-h-0 font-mono",

    composer = null,
    composerNote = $bindable(""),
    onSubmitComposer,
    onCancelComposer,
  }: Props = $props();

  // ---- Mode A state (self-contained line selection & inline comment composer) ----
  let selectedKeys = $state<Set<string>>(new Set());
  let lastClickedKey = $state<string | null>(null);
  let dragging = $state(false);
  let dragAnchorKey = $state<string | null>(null);
  let inlineComposer = $state<(CommentComposerDraft & { afterKey: string }) | null>(null);
  let inlineDraftNote = $state("");
  let editingCommentId = $state<string | null>(null);
  let editingCommentNote = $state("");

  const blocks = $derived.by(() => {
    if (!hunks) return { out: [] as NormalizedHunkBlock[], hidden: 0, flat: [] as NormalizedLine[] };
    let budget = maxLines;
    let hidden = 0;
    const out: NormalizedHunkBlock[] = [];
    const flat: NormalizedLine[] = [];

    for (let h = 0; h < hunks.length; h++) {
      const hunk = hunks[h];
      let o = hunk.oldStart;
      let n = hunk.newStart;
      const renderedLines: NormalizedLine[] = [];

      for (let i = 0; i < hunk.lines.length; i++) {
        const raw = hunk.lines[i];
        if (raw.startsWith("\\ No newline at end of file")) continue;
        const sign = (raw[0] === "+" || raw[0] === "-" ? raw[0] : " ") as NormalizedLine["sign"];
        const text = raw.length ? raw.slice(1) : "";
        const oldNo = numbered && sign !== "+" ? o : null;
        const newNo = numbered && sign !== "-" ? n : null;
        const side: ReviewCommentSide = sign === "-" ? "old" : sign === "+" ? "new" : "ctx";
        const anchorLine = side === "old" ? oldNo : newNo ?? oldNo;

        if (sign !== "+") o += 1;
        if (sign !== "-") n += 1;

        if (budget > 0) {
          const entry: NormalizedLine = {
            key: `${h}:${i}`,
            hunkIndex: h,
            lineIndex: i,
            sign,
            text,
            old: oldNo,
            new: newNo,
            side,
            anchorLine,
          };
          renderedLines.push(entry);
          flat.push(entry);
          budget -= 1;
        } else {
          hidden += 1;
        }
      }

      const header = numbered
        ? `@@ -${hunk.oldStart},${hunk.oldLines} +${hunk.newStart},${hunk.newLines} @@`
        : "Proposed: line numbers are known once it is applied";
      if (renderedLines.length) {
        out.push({ hunk, hunkIndex: h, header, lines: renderedLines });
      }
    }
    return { out, hidden, flat };
  });

  const interactiveHunks = $derived(!readOnly && numbered);

  function flatIndexOf(key: string): number {
    return blocks.flat.findIndex((l) => l.key === key);
  }

  function selectKeyRange(fromKey: string, toKey: string): void {
    const a = flatIndexOf(fromKey);
    const b = flatIndexOf(toKey);
    if (a < 0 || b < 0) return;
    const lo = Math.min(a, b);
    const hi = Math.max(a, b);
    const next = new Set<string>();
    for (let i = lo; i <= hi; i++) {
      const entry = blocks.flat[i];
      if (entry && entry.anchorLine !== null) next.add(entry.key);
    }
    selectedKeys = next;
  }

  function toggleHunkLine(line: NormalizedLine, shiftKey = false): void {
    if (!interactiveHunks || line.anchorLine === null) return;
    if (shiftKey && lastClickedKey) {
      selectKeyRange(lastClickedKey, line.key);
      return;
    }
    const next = new Set(selectedKeys);
    if (next.has(line.key)) next.delete(line.key);
    else next.add(line.key);
    selectedKeys = next;
    lastClickedKey = line.key;
  }

  function onHunkPointerDown(line: NormalizedLine, event: PointerEvent): void {
    if (!interactiveHunks || line.anchorLine === null) return;
    if ((event.target as Element | null)?.closest?.(".gp-diff-text")) return;
    event.preventDefault();
    dragging = true;
    dragAnchorKey = line.key;
    lastClickedKey = line.key;
    selectedKeys = new Set([line.key]);
    (event.currentTarget as HTMLElement | null)?.setPointerCapture?.(event.pointerId);
  }

  function onHunkPointerEnter(line: NormalizedLine): void {
    if (!dragging || !dragAnchorKey || line.anchorLine === null) return;
    selectKeyRange(dragAnchorKey, line.key);
  }

  function onHunkPointerUp(): void {
    dragging = false;
    dragAnchorKey = null;
  }

  function openInlineComposerForLine(line: NormalizedLine): void {
    if (!interactiveHunks || !onAddComment || line.anchorLine === null) return;
    inlineComposer = {
      filePath,
      startLine: line.anchorLine,
      endLine: line.anchorLine,
      side: line.side,
      snippet: `${line.sign}${line.text}`,
      afterKey: line.key,
    };
    inlineDraftNote = "";
  }

  function openInlineComposerForSelection(): void {
    if (!interactiveHunks || !onAddComment || selectedKeys.size === 0) return;
    const chosen = blocks.flat.filter((l) => selectedKeys.has(l.key) && l.anchorLine !== null);
    if (chosen.length === 0) return;
    const first = chosen[0];
    const last = chosen[chosen.length - 1];
    const lineNos = chosen.map((l) => l.anchorLine!);
    inlineComposer = {
      filePath,
      startLine: Math.min(...lineNos),
      endLine: Math.max(...lineNos),
      side: first.side,
      snippet: chosen.map((l) => `${l.sign}${l.text}`).join("\n"),
      afterKey: last.key,
    };
    inlineDraftNote = "";
  }

  function submitInlineComment(): void {
    if (!inlineComposer || !onAddComment || !inlineDraftNote.trim()) return;
    onAddComment({
      filePath: inlineComposer.filePath,
      startLine: inlineComposer.startLine,
      endLine: inlineComposer.endLine,
      side: inlineComposer.side,
      snippet: inlineComposer.snippet,
      note: inlineDraftNote.trim(),
    });
    inlineComposer = null;
    inlineDraftNote = "";
    selectedKeys = new Set();
  }

  function commentsOnLine(line: NormalizedLine): ReviewComment[] {
    if (comments.length === 0 || line.anchorLine === null) return [];
    return comments.filter(
      (c) =>
        (!filePath || c.filePath === filePath) &&
        c.side === line.side &&
        line.anchorLine! >= c.startLine &&
        line.anchorLine! <= c.endLine,
    );
  }

  function commentsEndingOnLine(line: NormalizedLine): ReviewComment[] {
    if (comments.length === 0 || line.anchorLine === null) return [];
    return comments.filter(
      (c) =>
        (!filePath || c.filePath === filePath) &&
        c.side === line.side &&
        c.endLine === line.anchorLine,
    );
  }

  function startEditInlineComment(comment: ReviewComment): void {
    editingCommentId = comment.id;
    editingCommentNote = comment.note;
  }

  function saveEditInlineComment(id: string): void {
    const trimmed = editingCommentNote.trim();
    if (!trimmed || !onUpdateComment) return;
    onUpdateComment(id, trimmed);
    editingCommentId = null;
    editingCommentNote = "";
  }
</script>

{#if lines !== undefined}
  <!-- Mode B: Virtualized unified diff lines (DiffViewer) -->
  <VirtualList
    items={lines}
    {rowHeight}
    {virtualize}
    {overscan}
    {contentWidth}
    bind:scrollTop
    class={listClass}
  >
    {#snippet row(_, index)}
      {@const line = prepareRow ? prepareRow(index) : lines[index]}
      {#if line}
        {@const selected = selectedLines?.has(index) ?? false}
        {@const tint =
          line.type === "add"
            ? "bg-ok/15"
            : line.type === "del"
              ? "bg-danger/15"
              : line.type === "hdr" || line.type === "meta"
                ? "bg-surfaceHover/70"
                : line.type === "binary"
                  ? "bg-warn/10"
                  : ""}
        <div
          class="group/diffrow flex w-full {wrapping ? 'items-start' : 'items-center'} {tint} {selected
            ? 'ring-1 ring-inset ring-accent/60'
            : ''} {line.type === 'add' ? 'hover:bg-ok/25' : line.type === 'del' ? 'hover:bg-danger/25' : 'hover:bg-surfaceHover/40'}"
          style={wrapping ? `min-height: ${rowHeight}px` : `height: ${rowHeight}px`}
          role="presentation"
          onpointerdown={(e) => onLinePointerDown?.(index, e)}
          onpointerenter={() => onLinePointerEnter?.(index)}
          onpointerup={() => onLinePointerUp?.()}
        >
          <span class="sticky left-0 flex shrink-0 self-stretch bg-background" style="z-index: {LAYERS.STICKY}">
            <span class="flex select-none items-center gap-1 self-stretch px-2 {tint}">
              {#if selectable}
                {#if line.type === "add" || line.type === "del"}
                  <button
                    type="button"
                    onclick={(e) => {
                      e.stopPropagation();
                      onToggleLine?.(index);
                    }}
                    onpointerdown={(e) => e.stopPropagation()}
                    class="flex h-3.5 w-3.5 shrink-0 select-none items-center justify-center rounded border {selected
                      ? 'border-accent bg-accent text-onAccent'
                      : 'border-edge hover:border-accent'}"
                    disabled={selectionDisabled}
                    title={selectionDisabled
                      ? selectionDisabledTitle
                      : selected
                        ? "Deselect line"
                        : "Select line for patch staging"}
                    aria-label={selected ? "Deselect line" : "Select line for patch staging"}
                  ></button>
                {:else}
                  <span class="w-3.5 shrink-0"></span>
                {/if}
              {/if}
              {#if !readOnly && onOpenCommentForLine && (line.type === "add" || line.type === "del" || line.type === "ctx")}
                {@const rowComments = lineCommentCount ? lineCommentCount(index) : 0}
                <button
                  type="button"
                  onclick={(e) => {
                    e.stopPropagation();
                    onOpenCommentForLine(index);
                  }}
                  onpointerdown={(e) => e.stopPropagation()}
                  class="flex h-3.5 min-w-3.5 shrink-0 items-center justify-center rounded px-0.5 text-micro {rowComments > 0
                    ? 'bg-accent/20 text-accent opacity-100'
                    : 'opacity-0 group-hover/diffrow:opacity-100 focus:opacity-100 text-accent hover:bg-accent/15'}"
                  data-testid="diff-line-comment-btn"
                  aria-label="Add review comment on line"
                  title={rowComments > 0
                    ? `${rowComments} anchored comment(s) — click to add another`
                    : "Add review comment on this line"}
                >
                  {#if rowComments > 0}
                    <span class="font-mono text-micro leading-none">{rowComments}</span>
                  {:else}
                    <MessageSquarePlus size={10} />
                  {/if}
                </button>
              {/if}
              <span
                class="shrink-0 text-right text-micro tabular-nums text-faint"
                style="width: {gutterDigits}ch">{line.oldNo ?? ""}</span
              >
              <span
                class="shrink-0 text-right text-micro tabular-nums text-faint"
                style="width: {gutterDigits}ch">{line.newNo ?? ""}</span
              >
              <span
                class="w-2 shrink-0 text-center font-semibold {line.type === 'add'
                  ? 'text-ok'
                  : line.type === 'del'
                    ? 'text-danger'
                    : 'text-transparent'}"
                >{line.type === "add" ? "+" : line.type === "del" ? "-" : " "}</span
              >
            </span>
          </span>

          {#if line.type === "hdr" && line.content.startsWith("@@")}
            <span class="flex min-w-0 flex-1 items-center gap-2 pr-3 text-meta text-textMuted">
              {#if hunkHeader}
                {@render hunkHeader(line, index)}
              {:else}
                <span class="truncate font-mono">{line.content}</span>
              {/if}
            </span>
          {:else if line.type === "meta" && line.content.startsWith("diff --git ")}
            <span class="flex min-w-0 flex-1 items-center gap-2 pr-3 font-sans text-meta">
              {#if fileHeader}
                {@render fileHeader(line, index)}
              {:else}
                <span class="truncate font-mono text-textMuted">{line.content}</span>
              {/if}
            </span>
          {:else if line.type === "meta"}
            <span class="min-w-0 pr-3 text-micro italic text-faint whitespace-pre">{line.content}</span>
          {:else if line.type === "binary"}
            <span class="flex min-w-0 items-center gap-2 pr-3 text-meta text-warn">
              <span class="shrink-0 rounded-sm bg-warn/20 px-1 font-sans">Binary</span>
              <span class="whitespace-pre">{line.content}</span>
            </span>
          {:else if line.type === "hdr"}
            <span class="min-w-0 pr-3 text-meta text-textMuted whitespace-pre">{line.content}</span>
          {:else}
            <span
              class="min-w-0 pr-3 {line.type === 'add'
                ? 'text-textPrimary'
                : line.type === 'del'
                  ? 'text-textPrimary'
                  : 'text-textPrimary/80'}"
            >
              {#if codeLine}
                {@render codeLine(line, index)}
              {:else}
                <span class="gp-diff-text min-w-0 {wrapping ? 'whitespace-pre-wrap wrap-break-word' : 'whitespace-pre'}">{line.content}</span>
              {/if}
            </span>
          {/if}
        </div>
      {/if}
    {/snippet}
  </VirtualList>

  {#if composer}
    <div
      class="shrink-0 border-t border-edge bg-surface px-3 py-2.5 font-sans text-xs space-y-2"
      data-testid="diff-comment-composer"
    >
      <div class="flex items-center justify-between gap-2">
        <span class="font-mono text-meta text-accent">
          Review comment · {composer.filePath}:{composer.startLine}{composer.endLine > composer.startLine ? `-${composer.endLine}` : ""}
        </span>
        <button
          type="button"
          class="gp-btn"
          data-variant="ghost"
          data-size="sm"
          onclick={() => onCancelComposer?.()}
        >
          Cancel
        </button>
      </div>
      {#if composer.snippet}
        <pre class="max-h-20 overflow-auto rounded border border-edge bg-background px-2 py-1 font-mono text-micro text-textMuted">{composer.snippet}</pre>
      {/if}
      <textarea
        class="gp-field-multi w-full min-h-14 font-sans text-xs"
        placeholder="Write review feedback for the agent…"
        aria-label={`Review comment for ${composer.filePath}:${composer.startLine}`}
        bind:value={composerNote}
        onkeydown={(e) => {
          if ((e.metaKey || e.ctrlKey) && e.key === "Enter") {
            e.preventDefault();
            onSubmitComposer?.();
          } else if (e.key === "Escape") {
            e.preventDefault();
            onCancelComposer?.();
          }
        }}
      ></textarea>
      <div class="flex items-center justify-end gap-2">
        <button
          type="button"
          class="gp-btn"
          data-variant="primary"
          data-size="sm"
          disabled={!composerNote.trim()}
          data-testid="diff-comment-submit"
          onclick={() => onSubmitComposer?.()}
        >
          Add comment
        </button>
      </div>
    </div>
  {/if}
{:else}
  <!-- Mode A: Normalized hunk list (MaviChanges) -->
  <div
    class="interactive-hunks font-mono text-meta select-text"
    role="table"
    aria-label={filePath ? `Changes in ${filePath}` : "Changes"}
    data-testid="interactive-diff-hunks"
    data-readonly={readOnly ? "true" : "false"}
  >
    {#each blocks.out as block (block.hunkIndex)}
      <div
        class="ih-hunk-head flex items-center justify-between gap-2 px-2.5 py-1 text-micro text-textMuted"
        role="row"
      >
        <span class="truncate font-mono">{block.header}</span>
        {#if !readOnly && hunkActions}
          <div class="flex shrink-0 items-center gap-1 font-sans">
            {@render hunkActions(block.hunk, block.hunkIndex)}
          </div>
        {/if}
      </div>

      {#each block.lines as line (line.key)}
        {@const selected = selectedKeys.has(line.key)}
        {@const lineComments = commentsOnLine(line)}
        {@const endingComments = commentsEndingOnLine(line)}
        <div
          class="ih-line group/ihrow flex items-center"
          class:bg-ok-tint={line.sign === "+"}
          class:bg-danger-tint={line.sign === "-"}
          class:ih-line-selected={selected}
          role="row"
          tabindex="-1"
          onpointerdown={(e) => onHunkPointerDown(line, e)}
          onpointerenter={() => onHunkPointerEnter(line)}
          onpointerup={onHunkPointerUp}
        >
          {#if interactiveHunks}
            <span class="ih-check-col flex items-center justify-center shrink-0">
              <input
                type="checkbox"
                checked={selected}
                aria-label={`Select line ${line.anchorLine ?? ""}`}
                class="h-3 w-3 cursor-pointer rounded border-edge bg-background accent-accent"
                onpointerdown={(e) => e.stopPropagation()}
                onclick={(e) => {
                  e.stopPropagation();
                  toggleHunkLine(line, e.shiftKey);
                }}
              />
            </span>
          {/if}
          {#if numbered}
            <span class="ih-num text-faint tabular-nums" aria-hidden="true">{line.old ?? ""}</span>
            <span class="ih-num text-faint tabular-nums" aria-hidden="true">{line.new ?? ""}</span>
          {/if}
          <span
            class="ih-sign"
            class:text-ok={line.sign === "+"}
            class:text-danger={line.sign === "-"}
            aria-label={line.sign === "+" ? "added" : line.sign === "-" ? "removed" : "context"}
          >{line.sign}</span>
          <span class="gp-diff-text whitespace-pre-wrap break-all min-w-0 flex-1 text-textPrimary">{line.text || " "}</span>
          {#if interactiveHunks && onAddComment && line.anchorLine !== null}
            <button
              type="button"
              onclick={(e) => {
                e.stopPropagation();
                openInlineComposerForLine(line);
              }}
              onpointerdown={(e) => e.stopPropagation()}
              class="mr-1.5 flex h-4 min-w-4 shrink-0 items-center justify-center rounded px-1 font-sans text-micro transition-opacity {lineComments.length > 0
                ? 'bg-accent text-onAccent opacity-100'
                : 'opacity-0 group-hover/ihrow:opacity-100 focus:opacity-100 text-accent hover:bg-accent/15'}"
              data-testid="diff-line-comment-btn"
              aria-label={`Add review comment on line ${line.anchorLine}`}
              title={lineComments.length > 0
                ? `${lineComments.length} comment(s) on this line — click to add another`
                : "Add review comment on this line"}
            >
              {#if lineComments.length > 0}
                <span class="font-mono leading-none">{lineComments.length}</span>
              {:else}
                <MessageSquarePlus size={11} aria-hidden="true" />
              {/if}
            </button>
          {/if}
        </div>

        <!-- Inline comment badges anchored to this line -->
        {#if endingComments.length > 0}
          {#each endingComments as comment (comment.id)}
            <div
              class="ih-inline-comment border-y border-edge/60 bg-surface px-3 py-1.5 font-sans text-xs"
              data-testid="inline-comment-badge"
            >
              {#if editingCommentId === comment.id}
                <div class="space-y-1.5">
                  <textarea
                    class="gp-field-multi w-full min-h-12 font-sans text-xs"
                    aria-label="Edit inline comment"
                    bind:value={editingCommentNote}
                    onkeydown={(e) => {
                      if ((e.metaKey || e.ctrlKey) && e.key === "Enter") {
                        e.preventDefault();
                        saveEditInlineComment(comment.id);
                      } else if (e.key === "Escape") {
                        e.preventDefault();
                        editingCommentId = null;
                      }
                    }}
                  ></textarea>
                  <div class="flex justify-end gap-1.5">
                    <button type="button" class="gp-btn" data-variant="ghost" data-size="sm" onclick={() => (editingCommentId = null)}>Cancel</button>
                    <button
                      type="button"
                      class="gp-btn"
                      data-variant="primary"
                      data-size="sm"
                      disabled={!editingCommentNote.trim()}
                      onclick={() => saveEditInlineComment(comment.id)}
                    >Save</button>
                  </div>
                </div>
              {:else}
                <div class="flex items-start justify-between gap-2">
                  <div class="flex min-w-0 items-start gap-1.5">
                    <MessageSquare size={12} class="mt-0.5 shrink-0 text-accent" aria-hidden="true" />
                    <span class="min-w-0 whitespace-pre-wrap break-words text-meta text-textPrimary">{comment.note}</span>
                  </div>
                  {#if !readOnly && (onUpdateComment || onRemoveComment)}
                    <div class="flex shrink-0 items-center gap-0.5">
                      {#if onUpdateComment}
                        <button
                          type="button"
                          class="gp-icon-btn text-textMuted hover:text-textPrimary"
                          data-size="sm"
                          aria-label="Edit inline comment"
                          onclick={() => startEditInlineComment(comment)}
                        >
                          <Pencil size={11} aria-hidden="true" />
                        </button>
                      {/if}
                      {#if onRemoveComment}
                        <button
                          type="button"
                          class="gp-icon-btn text-textMuted hover:text-danger"
                          data-size="sm"
                          aria-label="Remove inline comment"
                          onclick={() => onRemoveComment(comment.id)}
                        >
                          <Trash2 size={11} aria-hidden="true" />
                        </button>
                      {/if}
                    </div>
                  {/if}
                </div>
              {/if}
            </div>
          {/each}
        {/if}

        <!-- Inline comment composer directly beneath the target line -->
        {#if inlineComposer && inlineComposer.afterKey === line.key}
          <div
            class="border-y border-edge bg-surface px-3 py-2 font-sans text-xs space-y-2"
            data-testid="diff-comment-composer"
          >
            <div class="flex items-center justify-between gap-2">
              <span class="font-mono text-micro text-accent">
                Comment · {inlineComposer.filePath || "file"}:{inlineComposer.startLine}{inlineComposer.endLine > inlineComposer.startLine ? `-${inlineComposer.endLine}` : ""}
              </span>
              <button
                type="button"
                class="gp-btn"
                data-variant="ghost"
                data-size="sm"
                onclick={() => (inlineComposer = null)}
              >
                Cancel
              </button>
            </div>
            <textarea
              class="gp-field-multi w-full min-h-14 font-sans text-xs"
              placeholder="Write review feedback for the agent…"
              aria-label={`Review comment for ${inlineComposer.filePath}:${inlineComposer.startLine}`}
              bind:value={inlineDraftNote}
              onkeydown={(e) => {
                if ((e.metaKey || e.ctrlKey) && e.key === "Enter") {
                  e.preventDefault();
                  submitInlineComment();
                } else if (e.key === "Escape") {
                  e.preventDefault();
                  inlineComposer = null;
                }
              }}
            ></textarea>
            <div class="flex items-center justify-end gap-1.5">
              <button
                type="button"
                class="gp-btn"
                data-variant="primary"
                data-size="sm"
                disabled={!inlineDraftNote.trim()}
                data-testid="diff-comment-submit"
                onclick={submitInlineComment}
              >
                Add comment
              </button>
            </div>
          </div>
        {/if}
      {/each}
    {/each}

    {#if interactiveHunks && selectedKeys.size > 0 && onAddComment}
      <div
        class="flex items-center justify-between gap-2 border-t border-edge bg-surface px-2.5 py-1.5 font-sans text-xs"
        data-testid="hunk-selection-bar"
      >
        <span class="font-mono text-micro text-textMuted">
          {selectedKeys.size} line{selectedKeys.size === 1 ? "" : "s"} selected
        </span>
        <div class="flex items-center gap-1.5">
          <button
            type="button"
            class="gp-btn"
            data-variant="ghost"
            data-size="sm"
            onclick={() => (selectedKeys = new Set())}
          >
            Clear
          </button>
          <button
            type="button"
            class="gp-btn"
            data-variant="primary"
            data-size="sm"
            data-testid="hunk-selection-comment-btn"
            onclick={openInlineComposerForSelection}
          >
            <MessageSquarePlus size={11} aria-hidden="true" />
            <span>Comment on range</span>
          </button>
        </div>
      </div>
    {/if}

    {#if blocks.hidden > 0}
      <div class="px-2.5 py-1.5 text-micro text-textMuted">{blocks.hidden} more lines not shown</div>
    {/if}
  </div>
{/if}

<style>
  .interactive-hunks {
    border-radius: var(--gp-r-sm);
    overflow: hidden;
    border: 1px solid var(--gp-edge);
  }
  .ih-hunk-head {
    background: rgb(var(--c-surface-hover) / 0.65);
    border-bottom: 1px solid var(--gp-edge-soft);
  }
  .ih-line {
    line-height: 1.55;
    padding-right: 4px;
  }
  .ih-line-selected {
    box-shadow: inset 0 0 0 1px rgb(var(--c-accent) / 0.55);
  }
  .ih-check-col {
    width: 1.75rem;
    border-right: 1px solid var(--gp-edge-soft);
    align-self: stretch;
  }
  .ih-num {
    flex: 0 0 auto;
    width: 2.9em;
    padding-right: 0.45em;
    text-align: right;
    user-select: none;
  }
  .ih-sign {
    flex: 0 0 auto;
    width: 1.25em;
    text-align: center;
    user-select: none;
  }
  .bg-ok-tint {
    background-color: rgb(var(--c-ok) / 0.1);
  }
  .bg-danger-tint {
    background-color: rgb(var(--c-danger) / 0.1);
  }
</style>
