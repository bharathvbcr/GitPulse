<script lang="ts">
  import { ChevronDown, ChevronRight, FileDiff, Filter, MessageSquarePlus, Trash2 } from "@lucide/svelte";
  import { splitUnifiedPatch, type UnifiedFileStatus, type UnifiedPatchFile } from "../diff/unifiedPatch";
  import { buildCommentIndex } from "../diff/commentIndex";
  import {
    flattenUnifiedPatchRows,
    type UnifiedPatchFileLoadState,
  } from "../diff/unifiedPatchRows";
  import type { AddReviewCommentInput, ReviewComment, ReviewCommentSide } from "../diff/reviewComments";
  import VirtualList from "./VirtualList.svelte";

  interface Props {
    patch?: string;
    /** Pre-parsed or lazily-loaded file entries (used by paginated PR views). */
    files?: readonly UnifiedPatchFile[];
    /** Per-file loading, error, truncation, or omitted-patch status keyed by file path. */
    fileLoadStates?: Readonly<Record<string, UnifiedPatchFileLoadState>>;
    /** Called when the user expands or retries a file whose patch was omitted by the manifest. */
    onRequestFilePatch?: (filePath: string) => void;
    truncated?: boolean;
    redacted?: boolean;
    totalBytes?: number;
    emptyMessage?: string;
    defaultExpandLimit?: number;
    comments?: readonly ReviewComment[];
    onAddComment?: (input: Omit<AddReviewCommentInput, "scopeKey">) => void;
    onRemoveComment?: (id: string) => void;
  }

  let {
    patch = "",
    files: filesProp,
    fileLoadStates,
    onRequestFilePatch,
    truncated = false,
    redacted = false,
    totalBytes,
    emptyMessage = "No textual changes in this diff.",
    defaultExpandLimit = 6,
    comments = [],
    onAddComment,
    onRemoveComment,
  }: Props = $props();

  const ROW_HEIGHT = 24;
  const OVERSCAN = 16;
  const MAX_LIST_HEIGHT_PX = 560;

  let draftAnchor = $state<{
    filePath: string;
    lineNumber: number;
    side: ReviewCommentSide;
    snippet: string;
    rowKey: string;
  } | null>(null);
  let draftNote = $state("");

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

  const commentIndex = $derived(buildCommentIndex(comments));
  const files = $derived(filesProp ?? splitUnifiedPatch(patch));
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
  let lastPatchSource = "";

  function formatByteCount(bytes: number): string {
    if (bytes < 1024) return `${bytes} B`;
    if (bytes < 1024 * 1024) return `${Math.round(bytes / 1024)} KB`;
    return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
  }

  $effect(() => {
    if (filesProp !== undefined) {
      if (filesProp.length === 0) {
        expandedMap = {};
        fileFilter = "";
      }
      return;
    }
    if (patch !== lastPatchSource) {
      lastPatchSource = patch;
      expandedMap = {};
      fileFilter = "";
      draftAnchor = null;
    }
  });

  function defaultExpandedForKey(key: string): boolean {
    const sep = key.indexOf(":");
    const index = sep > 0 ? Number(key.slice(0, sep)) : -1;
    const file = index >= 0 ? files[index] : undefined;
    if (file && fileLoadStates?.[file.path]?.patchMissing) {
      return false;
    }
    return files.length <= defaultExpandLimit || (index >= 0 && index < 2);
  }

  function isExpanded(key: string): boolean {
    if (key in expandedMap) return expandedMap[key];
    return defaultExpandedForKey(key);
  }

  function toggleFile(key: string, file: UnifiedPatchFile) {
    const nextOpen = !isExpanded(key);
    expandedMap = { ...expandedMap, [key]: nextOpen };
    if (nextOpen) {
      const state = fileLoadStates?.[file.path];
      if (state?.patchMissing && !state.loading) {
        onRequestFilePatch?.(file.path);
      }
    }
  }

  function setAllExpanded(open: boolean) {
    const next: Record<string, boolean> = {};
    for (let i = 0; i < files.length; i += 1) {
      next[`${i}:${files[i].path}`] = open;
    }
    expandedMap = next;
  }

  const flattenedRows = $derived(
    flattenUnifiedPatchRows(indexedFiles, isExpanded, commentIndex, fileLoadStates),
  );

  const listHeightPx = $derived(
    Math.min(Math.max(flattenedRows.length * ROW_HEIGHT, ROW_HEIGHT), MAX_LIST_HEIGHT_PX),
  );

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

    <div
      class="flex flex-col rounded border border-border bg-background overflow-hidden"
      style="height: {listHeightPx}px;"
      data-testid="unified-patch-virtual-container"
    >
      <VirtualList
        items={flattenedRows}
        rowHeight={ROW_HEIGHT}
        overscan={OVERSCAN}
        contentWidth={true}
        key={(item) => item.key}
        class="flex-1 min-h-0 font-mono text-micro"
      >
        {#snippet row(item)}
          {#if item}
            {#if item.kind === "file-header"}
              <button
                type="button"
                style="height: {ROW_HEIGHT}px;"
                class="w-full flex items-center justify-between gap-2 px-2.5 text-left bg-surface/60 border-b border-border/60 hover:bg-surface transition-colors overflow-hidden"
                aria-expanded={item.open}
                data-testid="unified-file-header"
                onclick={() => toggleFile(item.fileKey, item.file)}
              >
                <span class="flex items-center gap-1.5 min-w-0 font-mono text-micro text-text">
                  {#if item.open}
                    <ChevronDown size={13} class="shrink-0 text-textMuted" />
                  {:else}
                    <ChevronRight size={13} class="shrink-0 text-textMuted" />
                  {/if}
                  <span class="truncate">
                    {#if item.file.oldPath && item.file.status === "renamed"}
                      {item.file.oldPath} → {item.file.path}
                    {:else}
                      {item.file.path}
                    {/if}
                  </span>
                </span>
                <span class="flex items-center gap-2 shrink-0 font-mono text-micro">
                  {#if item.commentCount > 0}
                    <span class="gp-chip" data-tone="accent" data-testid="unified-file-comment-count">
                      {item.commentCount} note{item.commentCount === 1 ? "" : "s"}
                    </span>
                  {/if}
                  {#if item.file.status !== "modified"}
                    <span class="gp-chip" data-tone={statusTone(item.file.status)}>{item.file.status}</span>
                  {/if}
                  {#if !item.file.binary}
                    <span class="text-ok">+{item.file.additions}</span>
                    <span class="text-danger">−{item.file.deletions}</span>
                  {/if}
                </span>
              </button>
            {:else if item.kind === "file-notice"}
              <div
                style="height: {ROW_HEIGHT}px;"
                class="flex items-center justify-between gap-2 px-3 text-micro font-mono overflow-hidden {item.tone === 'danger'
                  ? 'bg-danger/10 text-danger'
                  : item.tone === 'warn'
                    ? 'bg-warn/10 text-warn'
                    : 'text-textMuted'}"
                data-testid="unified-file-notice"
              >
                <span class="truncate">{item.message}</span>
                {#if item.retryFilePath && onRequestFilePatch}
                  <button
                    type="button"
                    class="gp-btn shrink-0 py-0! h-5 text-micro"
                    data-size="sm"
                    onclick={() => onRequestFilePatch?.(item.retryFilePath!)}
                  >
                    {item.tone === "danger" ? "Try again" : "Load diff"}
                  </button>
                {/if}
              </div>
            {:else if item.kind === "hunk-header"}
              <div
                style="height: {ROW_HEIGHT}px;"
                class="flex items-center bg-accent/5 text-textMuted px-2.5 select-none whitespace-pre overflow-hidden"
              >
                {item.header}
              </div>
            {:else if item.kind === "diff-line"}
              <div
                style="height: {ROW_HEIGHT}px;"
                data-testid="unified-diff-line"
                class="group flex items-center whitespace-pre overflow-hidden {item.line.kind === 'add'
                  ? 'bg-ok/10 text-text'
                  : item.line.kind === 'del'
                    ? 'bg-danger/10 text-text'
                    : item.line.kind === 'meta'
                      ? 'text-textMuted italic'
                      : 'text-textMuted'}"
              >
                {#if onAddComment && item.lineNum > 0 && item.line.kind !== "meta"}
                  <button
                    type="button"
                    class="w-5 h-full shrink-0 flex items-center justify-center opacity-0 group-hover:opacity-100 focus:opacity-100 text-accent hover:bg-accent/15"
                    aria-label={`Comment on ${item.filePath}:${item.lineNum}`}
                    title={`Add review comment at ${item.filePath}:${item.lineNum}`}
                    data-testid="unified-line-comment-btn"
                    onclick={() => {
                      draftAnchor = {
                        filePath: item.filePath,
                        lineNumber: item.lineNum,
                        side: item.side,
                        snippet: `${item.line.kind === "add" ? "+" : item.line.kind === "del" ? "-" : " "} ${item.line.text}`,
                        rowKey: item.key,
                      };
                      draftNote = "";
                    }}
                  >
                    <MessageSquarePlus size={11} />
                  </button>
                {/if}
                <span class="w-10 shrink-0 px-1.5 text-right select-none opacity-60">{item.line.oldLine ?? ""}</span>
                <span class="w-10 shrink-0 pr-2 pl-1.5 text-right select-none opacity-60">{item.line.newLine ?? ""}</span>
                <span class="w-5 shrink-0 text-center select-none">{item.line.kind === "add" ? "+" : item.line.kind === "del" ? "-" : item.line.kind === "meta" ? "\\" : " "}</span>
                <span class="px-1.5 flex-1">{item.line.text}</span>
              </div>
            {:else if item.kind === "inline-comment"}
              <div
                style="height: {ROW_HEIGHT}px;"
                class="flex items-center justify-between gap-2 border-y border-accent/30 bg-accent/10 px-3 font-sans text-micro text-textPrimary overflow-hidden"
                data-testid="unified-inline-comment"
              >
                <div class="flex items-center gap-2 min-w-0 flex-1">
                  <span class="font-mono text-accent shrink-0">
                    {item.comment.filePath}:{item.comment.startLine}{item.comment.endLine > item.comment.startLine ? `-${item.comment.endLine}` : ""}
                  </span>
                  <span class="truncate" title={item.comment.note}>{item.comment.note}</span>
                </div>
                {#if onRemoveComment}
                  <button
                    type="button"
                    class="gp-icon-btn text-textMuted hover:text-danger shrink-0"
                    data-size="sm"
                    aria-label="Remove review comment"
                    onclick={() => onRemoveComment?.(item.comment.id)}
                  >
                    <Trash2 size={11} />
                  </button>
                {/if}
              </div>
            {/if}
          {/if}
        {/snippet}
      </VirtualList>
    </div>

    {#if draftAnchor}
      <div class="rounded border border-accent/35 bg-surface p-2 font-sans space-y-1.5" data-testid="unified-comment-composer">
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
  {/if}
</div>
