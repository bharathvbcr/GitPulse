<script lang="ts" module>
  import type { UnifiedDiffLine, UnifiedFileStatus } from "../diff/unifiedPatch";

  export type VirtualizedDiffRow =
    | {
        kind: "file-header";
        rowKey: string;
        fileKey: string;
        path: string;
        oldPath: string | null;
        status: UnifiedFileStatus;
        additions: number;
        deletions: number;
        binary: boolean;
        expanded: boolean;
      }
    | {
        kind: "hunk-header";
        rowKey: string;
        filePath: string;
        header: string;
      }
    | {
        kind: "line";
        rowKey: string;
        filePath: string;
        line: UnifiedDiffLine;
      }
    | {
        kind: "notice";
        rowKey: string;
        filePath: string;
        text: string;
      }
    | {
        kind: "chunk-sentinel";
        rowKey: string;
        filePath: string;
        loadedLines: number;
        totalLines: number;
        nextStartLine: number;
        loading: boolean;
      };
</script>

<script lang="ts" generics="T = VirtualizedDiffRow">
  import type { Snippet } from "svelte";
  import { ChevronDown, ChevronRight, MessageSquarePlus, Trash2 } from "@lucide/svelte";
  import VirtualList from "./VirtualList.svelte";
  import {
    EMPTY_COMMENT_INDEX,
    lookupFileCommentCount,
    lookupLineComments,
    type CommentIndex,
  } from "../diff/commentIndex";
  import type { AddReviewCommentInput, ReviewCommentSide } from "../diff/reviewComments";

  interface Props {
    /** Rows rendered by the shared virtualized engine. */
    items: readonly T[];
    /** Estimated/fixed row height in px. */
    rowHeight?: number;
    /** Keeps virtualization active even when word wrap is enabled via measured row heights. */
    wrapping?: boolean;
    /** Force variable-height measurement (e.g. when inline comments or file headers vary in height). */
    variableHeight?: boolean;
    overscan?: number;
    scrollTop?: number;
    class?: string;
    /** Custom row renderer (used by DiffViewer for unified/split code rows). */
    row?: Snippet<[item: T | undefined, index: number]>;
    /** Built-in patch row controls (used by UnifiedPatchView, PullRequestDetail, TurnCheckpointsPanel). */
    commentIndex?: CommentIndex;
    onToggleFile?: (fileKey: string) => void;
    onAddComment?: (input: Omit<AddReviewCommentInput, "scopeKey">) => void;
    onRemoveComment?: (id: string) => void;
    onRequestChunk?: (filePath: string, nextStartLine: number) => void;
  }

  let {
    items,
    rowHeight = 20,
    wrapping = false,
    variableHeight = false,
    overscan = 20,
    scrollTop = $bindable(0),
    class: className = "",
    row: customRow,
    commentIndex = EMPTY_COMMENT_INDEX,
    onToggleFile,
    onAddComment,
    onRemoveComment,
    onRequestChunk,
  }: Props = $props();

  let draftAnchor = $state<{
    filePath: string;
    lineNumber: number;
    side: ReviewCommentSide;
    snippet: string;
    rowKey: string;
  } | null>(null);
  let draftNote = $state("");

  const effectiveVariableHeight = $derived(
    wrapping || variableHeight || commentIndex.total > 0 || draftAnchor !== null
  );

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

  /**
   * Automatically triggers a bounded chunk load when a chunk-load sentinel row
   * scrolls into the active virtualized window.
   */
  function autoLoadSentinel(
    _node: HTMLElement,
    params: { filePath: string; nextStartLine: number; loading: boolean },
  ) {
    let lastRequested = "";
    const maybeTrigger = (p: { filePath: string; nextStartLine: number; loading: boolean }) => {
      if (p.loading || !onRequestChunk) return;
      const key = `${p.filePath}:${p.nextStartLine}`;
      if (lastRequested === key) return;
      lastRequested = key;
      queueMicrotask(() => onRequestChunk?.(p.filePath, p.nextStartLine));
    };
    maybeTrigger(params);
    return {
      update(next: { filePath: string; nextStartLine: number; loading: boolean }) {
        maybeTrigger(next);
      },
    };
  }
</script>

<VirtualList
  {items}
  {rowHeight}
  virtualize={true}
  variableHeight={effectiveVariableHeight}
  {overscan}
  contentWidth={!wrapping}
  bind:scrollTop
  class={className}
>
  {#snippet row(item, index)}
    {#if customRow}
      {@render customRow(item, index)}
    {:else if item}
      {@const patchRow = item as unknown as VirtualizedDiffRow}
      {#if patchRow.kind === "file-header"}
        {@const count = lookupFileCommentCount(commentIndex, patchRow.path)}
        <div class="border-t first:border-t-0 border-border bg-surface/60">
          <button
            type="button"
            class="w-full flex items-center justify-between gap-2 px-2.5 py-1.5 text-left hover:bg-background/80 transition-colors"
            aria-expanded={patchRow.expanded}
            onclick={() => onToggleFile?.(patchRow.fileKey)}
          >
            <span class="flex items-center gap-1.5 min-w-0 font-mono text-micro text-text">
              {#if patchRow.expanded}
                <ChevronDown size={13} class="shrink-0 text-textMuted" />
              {:else}
                <ChevronRight size={13} class="shrink-0 text-textMuted" />
              {/if}
              <span class="truncate">
                {#if patchRow.oldPath && patchRow.status === "renamed"}
                  {patchRow.oldPath} → {patchRow.path}
                {:else}
                  {patchRow.path}
                {/if}
              </span>
            </span>
            <span class="flex items-center gap-2 shrink-0 font-mono text-micro">
              {#if count > 0}
                <span class="gp-chip" data-tone="accent" data-testid="unified-file-comment-count">
                  {count} note{count === 1 ? "" : "s"}
                </span>
              {/if}
              {#if patchRow.status !== "modified"}
                <span class="gp-chip" data-tone={statusTone(patchRow.status)}>{patchRow.status}</span>
              {/if}
              {#if !patchRow.binary}
                <span class="text-ok">+{patchRow.additions}</span>
                <span class="text-danger">−{patchRow.deletions}</span>
              {/if}
            </span>
          </button>
        </div>
      {:else if patchRow.kind === "hunk-header"}
        <div class="bg-accent/5 text-textMuted px-2.5 py-0.5 font-mono text-micro leading-[18px] select-none">
          {patchRow.header}
        </div>
      {:else if patchRow.kind === "notice"}
        <div class="px-3 py-2 text-micro font-mono text-textMuted">
          {patchRow.text}
        </div>
      {:else if patchRow.kind === "chunk-sentinel"}
        <div
          class="px-2.5 py-1.5 flex items-center justify-between gap-2 text-micro text-textMuted border-t border-border/50 bg-background/60"
          data-testid="diff-chunk-sentinel"
          use:autoLoadSentinel={{
            filePath: patchRow.filePath,
            nextStartLine: patchRow.nextStartLine,
            loading: patchRow.loading,
          }}
        >
          <span>
            {patchRow.loading
              ? `Loading more lines of ${patchRow.filePath}…`
              : `Loaded ${patchRow.loadedLines.toLocaleString()} of ${patchRow.totalLines.toLocaleString()} lines in ${patchRow.filePath}`}
          </span>
          {#if onRequestChunk}
            <button
              type="button"
              class="gp-btn shrink-0"
              data-size="sm"
              disabled={patchRow.loading}
              onclick={() => onRequestChunk?.(patchRow.filePath, patchRow.nextStartLine)}
            >
              {patchRow.loading ? "Loading…" : "Load more lines"}
            </button>
          {/if}
        </div>
      {:else if patchRow.kind === "line"}
        {@const line = patchRow.line}
        {@const side: ReviewCommentSide = line.kind === "del" ? "old" : line.kind === "add" ? "new" : "ctx"}
        {@const lineNum = side === "old" ? (line.oldLine ?? 0) : (line.newLine ?? line.oldLine ?? 0)}
        {@const lineComments = lineNum > 0 ? lookupLineComments(commentIndex, patchRow.filePath, lineNum, side) : []}
        <div class="font-mono text-micro leading-[18px]">
          <div
            class="group flex items-stretch {wrapping ? 'whitespace-pre-wrap break-all' : 'whitespace-pre'} {line.kind === 'add'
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
                aria-label={`Comment on ${patchRow.filePath}:${lineNum}`}
                title={`Add review comment at ${patchRow.filePath}:${lineNum}`}
                data-testid="unified-line-comment-btn"
                onclick={() => {
                  draftAnchor = {
                    filePath: patchRow.filePath,
                    lineNumber: lineNum,
                    side,
                    snippet: `${line.kind === "add" ? "+" : line.kind === "del" ? "-" : " "} ${line.text}`,
                    rowKey: patchRow.rowKey,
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
            <span class="px-1.5 flex-1 min-w-0">{line.text}</span>
          </div>
          {#each lineComments as c (c.id)}
            <div
              class="mx-4 my-1 flex items-start justify-between gap-2 rounded border border-accent/35 bg-accent/10 px-2.5 py-1.5 font-sans text-micro text-textPrimary"
              data-testid="unified-inline-comment"
            >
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
          {#if draftAnchor?.rowKey === patchRow.rowKey}
            <div class="mx-4 my-1 rounded border border-accent/35 bg-surface p-2 font-sans space-y-1.5" data-testid="unified-comment-composer">
              <div class="text-micro font-mono text-textMuted">
                Comment on {draftAnchor.filePath}:{draftAnchor.lineNumber}
              </div>
              <textarea
                class="gp-field-multi w-full min-h-12 text-xs"
                placeholder="Write review note for the agent…"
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
                <button type="button" class="gp-btn" data-size="sm" data-variant="primary" disabled={!draftNote.trim()} onclick={submitDraftComment}>Add comment</button>
              </div>
            </div>
          {/if}
        </div>
      {/if}
    {/if}
  {/snippet}
</VirtualList>
